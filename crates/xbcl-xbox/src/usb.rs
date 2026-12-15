//! A USB host controller (OHCI) with a gamepad on its first port.
//!
//! OHCI is the standard the Xbox's two controllers follow. The software
//! (the game's input library) does not talk to devices directly: it builds
//! lists of *endpoint descriptors* (ED) and *transfer descriptors* (TD) in
//! memory and tells the controller where they are. The controller walks the
//! lists on its own, performs each transfer against the device on the other
//! end, writes the results back and reports completion in a "done queue" and
//! an interrupt. So this model has three jobs: the controller's registers
//! (in [`crate::peripherals`]), walking those lists ([`Ohci::process`]), and
//! the devices at the far end ([`Device`]: here a hub and a gamepad).
//!
//! The wire-level details (descriptor formats, control request numbers, the
//! hub's port requests) are from the USB 1.1 specification; the Xbox
//! controller's own descriptors and report layout are from the community's
//! documentation of the controller. How a real Xbox library probes them is
//! discovered by running one, and every control request is recorded so a
//! report shows what was asked.

use crate::memory::GuestMemory;

/// Physical address -> game address (the RAM window).
const RAM: u32 = 0x8000_0000;

// ---- the gamepad's state --------------------------------------------------

/// What the controller reports: the original Xbox pad's layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pad {
    /// Digital buttons: bit 0 up, 1 down, 2 left, 3 right, 4 start, 5 back, 6 left stick, 7 right stick.
    pub buttons: u8,
    /// Analog buttons 0..255: A, B, X, Y, black, white.
    pub analog: [u8; 6],
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_stick: (i16, i16),
    pub right_stick: (i16, i16),
}

impl Pad {
    /// The 20-byte input report the controller sends on its interrupt endpoint.
    pub fn report(&self) -> Vec<u8> {
        let mut r = vec![0u8, 20, self.buttons, 0];
        r.extend_from_slice(&self.analog);
        r.push(self.left_trigger);
        r.push(self.right_trigger);
        for v in [self.left_stick.0, self.left_stick.1, self.right_stick.0, self.right_stick.1] {
            r.extend_from_slice(&v.to_le_bytes());
        }
        r
    }
}

// ---- devices -------------------------------------------------------------

/// What a device does on the bus.
pub trait Device: std::fmt::Debug + Send {
    /// A control transfer: the 8 setup bytes and any data sent with it. `Some(bytes)` is
    /// the reply (empty for a request with no data back); `None` is a stall (unsupported).
    fn control(&mut self, setup: &[u8; 8], data: &[u8]) -> Option<Vec<u8>>;
    /// A poll of an interrupt IN endpoint: `Some(report)` or `None` for "nothing new" (NAK).
    fn interrupt_in(&mut self, endpoint: u8) -> Option<Vec<u8>>;
    /// Data sent to an interrupt/bulk OUT endpoint.
    fn out(&mut self, _endpoint: u8, _data: &[u8]) {}
    /// A bus reset: back to the unconfigured state.
    fn reset(&mut self) {}
    /// A new pad state, if this device is a pad (or has one downstream).
    fn set_pad(&mut self, _pad: Pad) {}
    /// The device on downstream port `port` (0-based), for hubs.
    fn child(&mut self, _port: usize) -> Option<&mut (dyn Device + 'static)> {
        None
    }
    /// Called after a successful control request so a hub can report which downstream port was reset.
    fn last_reset_port(&mut self) -> Option<usize> {
        None
    }
}

fn descriptor_request(setup: &[u8; 8]) -> Option<(u8, u8, usize)> {
    // GET_DESCRIPTOR (standard, device-to-host): (type, index, wLength)
    (setup[0] == 0x80 && setup[1] == 6).then(|| (setup[3], setup[2], u16::from_le_bytes([setup[6], setup[7]]) as usize))
}

fn cut(mut bytes: Vec<u8>, max: usize) -> Vec<u8> {
    bytes.truncate(max);
    bytes
}

/// The standard requests every device answers the same way.
fn standard(setup: &[u8; 8], device: &[u8], config: &[u8]) -> Option<Vec<u8>> {
    if let Some((kind, _index, length)) = descriptor_request(setup) {
        return match kind {
            1 => Some(cut(device.to_vec(), length)),
            2 => Some(cut(config.to_vec(), length)),
            _ => None,
        };
    }
    match (setup[0], setup[1]) {
        (0x00, 9) => Some(Vec::new()),             // SET_CONFIGURATION
        (0x00, 5) => Some(Vec::new()),             // SET_ADDRESS (the bus layer tracks the address)
        (0x80, 0) => Some(vec![0, 0]),             // GET_STATUS
        (0x80, 8) => Some(vec![1]),                // GET_CONFIGURATION
        (0x01, 11) | (0x02, 3) | (0x02, 1) => Some(Vec::new()), // SET_INTERFACE, endpoint halt set/clear
        _ => None,
    }
}

/// The Xbox controller: a gamepad that also speaks the XID class requests.
#[derive(Debug, Default)]
pub struct Gamepad {
    pad: Pad,
    /// Whether the last report has been sent (reports go out whenever the state changes
    /// and at least once after configuration).
    sent: bool,
}

const GAMEPAD_DEVICE: [u8; 18] = [18, 1, 0x10, 0x01, 0, 0, 0, 8, 0x5E, 0x04, 0x02, 0x02, 0x00, 0x01, 0, 0, 0, 1];
const GAMEPAD_CONFIG: [u8; 32] = [
    9, 2, 32, 0, 1, 1, 0, 0x80, 50, // configuration
    9, 4, 0, 0, 2, 0x58, 0x42, 0, 0, // interface: class XID
    7, 5, 0x82, 3, 32, 0, 4, // endpoint 2 IN, interrupt
    7, 5, 0x02, 3, 32, 0, 4, // endpoint 2 OUT, interrupt
];

impl Device for Gamepad {
    fn control(&mut self, setup: &[u8; 8], _data: &[u8]) -> Option<Vec<u8>> {
        let length = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        match (setup[0], setup[1], u16::from_le_bytes([setup[2], setup[3]])) {
            // The XID class descriptor: bLength, type 0x42, bcdXid 1.00, gamepad (type 1, subtype 2),
            // input report 20 bytes, output report 6 bytes, four unused alternate product ids.
            (0xC1, 6, 0x4200) => Some(cut(vec![16, 0x42, 0, 1, 1, 2, 20, 6, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], length)),
            // Input / output capabilities: which report bits exist (all of them).
            (0xC1, 1, 0x0100) => Some(cut(vec![0, 20, 0xFF, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], length)),
            (0xC1, 1, 0x0200) => Some(cut(vec![0, 6, 0xFF, 0xFF, 0xFF, 0xFF], length)),
            // GET_REPORT (HID-style, class request): the current input report.
            (0xA1, 1, 0x0100) => Some(cut(self.pad.report(), length)),
            (0x21, 9, _) => Some(Vec::new()), // SET_REPORT (rumble) over the control pipe
            _ => standard(setup, &GAMEPAD_DEVICE, &GAMEPAD_CONFIG),
        }
    }

    fn interrupt_in(&mut self, endpoint: u8) -> Option<Vec<u8>> {
        if endpoint != 2 {
            return None;
        }
        // Like a real pad: answer a poll with a report only when the state has changed since
        // the last one sent (and once at the start), otherwise NAK. A report every millisecond
        // would raise a controller interrupt every millisecond for nothing.
        if self.sent {
            return None;
        }
        self.sent = true;
        Some(self.pad.report())
    }

    fn set_pad(&mut self, pad: Pad) {
        if pad != self.pad {
            self.sent = false;
        }
        self.pad = pad;
    }

    fn reset(&mut self) {
        self.sent = false;
    }
}

/// The hub inside the controller cable: downstream port 1 is the gamepad.
#[derive(Debug)]
pub struct Hub {
    /// Per downstream port: the device on it, and the port's status flags.
    ports: Vec<HubPort>,
    /// Which ports changed since the host last looked (for the status-change endpoint).
    pub log: Vec<String>,
    reset_port: Option<usize>,
}

#[derive(Debug)]
struct HubPort {
    device: Option<Box<dyn Device>>,
    /// wPortStatus: connection 0, enable 1, suspend 2, overcurrent 3, reset 4, power 8.
    status: u16,
    /// wPortChange: connection 0, enable 1, suspend 2, overcurrent 3, reset 4.
    change: u16,
}

const HUB_DEVICE: [u8; 18] = [18, 1, 0x10, 0x01, 9, 0, 0, 64, 0x5E, 0x04, 0x88, 0x02, 0x00, 0x01, 0, 0, 0, 1];
const HUB_CONFIG: [u8; 25] = [
    9, 2, 25, 0, 1, 1, 0, 0xE0, 50, // configuration (self powered)
    9, 4, 0, 0, 1, 9, 0, 0, 0, // interface: hub
    7, 5, 0x81, 3, 1, 0, 255, // endpoint 1 IN: status change
];

impl Hub {
    pub fn with_gamepad() -> Self {
        let mut ports = vec![HubPort { device: Some(Box::new(Gamepad::default())), status: 0x0101, change: 1 }];
        // The two expansion slots (memory units, headset) are empty.
        ports.push(HubPort { device: None, status: 0, change: 0 });
        ports.push(HubPort { device: None, status: 0, change: 0 });
        Self { ports, log: Vec::new(), reset_port: None }
    }
}

impl Device for Hub {
    fn control(&mut self, setup: &[u8; 8], data: &[u8]) -> Option<Vec<u8>> {
        let (req_type, request, value, index, length) =
            (setup[0], setup[1], u16::from_le_bytes([setup[2], setup[3]]), u16::from_le_bytes([setup[4], setup[5]]) as usize, u16::from_le_bytes([setup[6], setup[7]]) as usize);
        match (req_type, request) {
            // GET_DESCRIPTOR(hub): length, type 0x29, number of ports, characteristics, power-on time, current, removable, power mask
            (0xA0, 6) => Some(cut(vec![9, 0x29, self.ports.len() as u8, 0x09, 0, 10, 0, 0, 0xFF], length)),
            // GET_HUB_STATUS
            (0xA0, 0) => Some(vec![0, 0, 0, 0]),
            // GET_PORT_STATUS
            (0xA3, 0) => {
                let p = self.ports.get(index.checked_sub(1)?)?;
                let mut out = p.status.to_le_bytes().to_vec();
                out.extend_from_slice(&p.change.to_le_bytes());
                Some(out)
            }
            // SET_PORT_FEATURE
            (0x23, 3) => {
                let p = self.ports.get_mut(index.checked_sub(1)?)?;
                match value {
                    4 => {
                        // PORT_RESET: completes at once, leaves the port enabled with a reset-change flag
                        if let Some(d) = p.device.as_mut() {
                            d.reset();
                        }
                        p.status |= 0x0002;
                        p.change |= 0x0010;
                        self.reset_port = Some(index - 1);
                    }
                    8 => p.status |= 0x0100, // PORT_POWER
                    _ => {}
                }
                Some(Vec::new())
            }
            // CLEAR_PORT_FEATURE
            (0x23, 1) => {
                let p = self.ports.get_mut(index.checked_sub(1)?)?;
                match value {
                    16 => p.change &= !1,
                    17 => p.change &= !2,
                    18 => p.change &= !4,
                    19 => p.change &= !8,
                    20 => p.change &= !0x10,
                    1 => p.status &= !2,
                    8 => p.status &= !0x0100,
                    _ => {}
                }
                Some(Vec::new())
            }
            _ => standard(setup, &HUB_DEVICE, &HUB_CONFIG),
        }
        .inspect(|_| {
            let _ = data;
        })
    }

    fn interrupt_in(&mut self, endpoint: u8) -> Option<Vec<u8>> {
        if endpoint != 1 {
            return None;
        }
        // Status-change bitmap: bit n is "port n has a change" (bit 0 is the hub itself).
        let mut map = 0u8;
        for (i, p) in self.ports.iter().enumerate() {
            if p.change != 0 {
                map |= 1 << (i + 1);
            }
        }
        (map != 0).then(|| vec![map])
    }

    fn reset(&mut self) {}

    fn child(&mut self, port: usize) -> Option<&mut (dyn Device + 'static)> {
        self.ports.get_mut(port)?.device.as_deref_mut()
    }

    fn last_reset_port(&mut self) -> Option<usize> {
        self.reset_port.take()
    }

    fn set_pad(&mut self, pad: Pad) {
        for p in &mut self.ports {
            if let Some(d) = p.device.as_mut() {
                d.set_pad(pad);
            }
        }
    }
}


// ---- the controller --------------------------------------------------------

/// Where a device sits: a root port, and for a device behind a hub, that hub's port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    root: usize,
    hub_port: Option<usize>,
}

/// OHCI's root-hub port status bits.
const CCS: u32 = 1;
const PES: u32 = 1 << 1;
const PRS: u32 = 1 << 4;
const PPS: u32 = 1 << 8;
const CSC: u32 = 1 << 16;
const PRSC: u32 = 1 << 20;

/// Interrupt status bits.
const INT_WDH: u32 = 1 << 1;
const INT_SF: u32 = 1 << 2;
const INT_RHSC: u32 = 1 << 6;

pub struct Ohci {
    pub control: u32,
    pub command_status: u32,
    pub interrupt_status: u32,
    pub interrupt_enable: u32,
    pub hcca: u32,
    pub control_head: u32,
    pub bulk_head: u32,
    pub fm_interval: u32,
    pub frame: u16,
    pub port_status: [u32; 2],
    /// The device (a hub) on each root port.
    root: [Option<Box<dyn Device>>; 2],
    /// The finished-TD queue, newest first, waiting to be handed to the host.
    done: u32,
    /// Devices that have been given an address.
    attached: Vec<(u8, Place)>,
    /// The device currently answering at address 0 (just reset, not yet addressed).
    default_slot: Option<Place>,
    /// Data waiting to go back on the next IN of a control transfer, per device address.
    pending_in: std::collections::HashMap<u8, Vec<u8>>,
    /// Every control request seen, for the report.
    pub requests: Vec<String>,
    pub transfers: u64,
    /// How many times the done queue was handed to the host, and how many interrupts it raised.
    pub done_batches: u64,
    /// Ranges where a "physical" address is also the game address (see [`Ohci::phys`]).
    pub identity: Vec<(u32, u32)>,
}

impl std::fmt::Debug for Ohci {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ohci {{ control: {:#x}, hcca: {:#x}, frame: {} }}", self.control, self.hcca, self.frame)
    }
}

impl Default for Ohci {
    fn default() -> Self {
        Self::new(false)
    }
}

impl Ohci {
    /// `with_controller`: plug an Xbox controller (a hub with a gamepad) into root port 1.
    pub fn new(with_controller: bool) -> Self {
        let mut o = Self {
            control: 0,
            command_status: 0,
            interrupt_status: 0,
            interrupt_enable: 0,
            hcca: 0,
            control_head: 0,
            bulk_head: 0,
            fm_interval: 0x2EDF,
            frame: 0,
            port_status: [0; 2],
            root: [None, None],
            done: 0,
            attached: Vec::new(),
            default_slot: None,
            pending_in: std::collections::HashMap::new(),
            requests: Vec::new(),
            transfers: 0,
            done_batches: 0,
            identity: Vec::new(),
        };
        if with_controller {
            o.root[0] = Some(Box::new(Gamepad::default()));
            o.port_status[0] = CCS | CSC | PPS; // connected, with the connect change pending
            o.interrupt_status |= INT_RHSC;
        }
        o
    }

    pub fn set_pad(&mut self, pad: Pad) {
        for d in self.root.iter_mut().flatten() {
            d.set_pad(pad);
        }
    }

    pub fn write_port(&mut self, port: usize, value: u32) {
        if self.requests.len() < 80 {
            self.requests.push(format!("root port {port} write {value:#x} (was {:#x})", self.port_status[port]));
        }
        let s = &mut self.port_status[port];
        *s &= !(value & 0x001F_0000); // write 1 to clear the change bits
        if value & 1 != 0 {
            *s &= !PES; // ClearPortEnable (the bit that reads as "device connected" writes as "disable")
        }
        if value & PES != 0 {
            *s |= PES;
        }
        if value & PPS != 0 {
            *s |= PPS;
        }
        if value & (1 << 9) != 0 {
            *s &= !PPS;
        }
        if value & PRS != 0 && *s & CCS != 0 {
            // SetPortReset: the reset is over at once; the port comes up enabled.
            *s |= PES | PRSC;
            if let Some(d) = self.root[port].as_mut() {
                d.reset();
            }
            self.attached.retain(|(_, p)| p.root != port);
            self.default_slot = Some(Place { root: port, hub_port: None });
            self.interrupt_status |= INT_RHSC;
        }
    }

    /// Whether the controller is raising its interrupt line right now.
    pub fn interrupt_asserted(&self) -> bool {
        self.interrupt_enable & (1 << 31) != 0 && self.interrupt_status & self.interrupt_enable & 0x7F != 0
    }

    /// Where a physical address the game gave a device really is in this process: itself if it is in
    /// one of the identity ranges, otherwise an offset into the RAM window.
    fn phys(&self, p: u32) -> u32 {
        if self.identity.iter().any(|&(s, e)| p >= s && p < e) || p >= RAM { p } else { RAM + p }
    }

    fn device_at(&mut self, place: Place) -> Option<&mut (dyn Device + 'static)> {
        let hub = self.root.get_mut(place.root)?.as_deref_mut()?;
        match place.hub_port {
            None => Some(hub),
            Some(p) => hub.child(p),
        }
    }

    fn place_of(&self, address: u8) -> Option<Place> {
        if address == 0 {
            self.default_slot
        } else {
            self.attached.iter().find(|(a, _)| *a == address).map(|(_, p)| *p)
        }
    }

    /// Runs one frame (1 ms): walks the control list and the periodic (interrupt) list, performs
    /// what it finds, retires finished transfers to the done queue and raises interrupts.
    pub fn process(&mut self, mem: &mut dyn GuestMemory) {
        self.frame = self.frame.wrapping_add(1);
        let operational = (self.control >> 6) & 3 == 2;
        if !operational || self.hcca == 0 {
            return;
        }
        if self.control & (1 << 4) != 0 {
            self.walk_list(mem, self.control_head);
        }
        if self.control & (1 << 2) != 0 {
            // The periodic list: 32 interrupt heads in the HCCA, each a chain of endpoints.
            let mut seen = Vec::new();
            for slot in 0..32u32 {
                if let Some(head) = mem.read_u32(self.phys(self.hcca + slot * 4)) {
                    if head != 0 && !seen.contains(&head) {
                        seen.push(head);
                        self.walk_list(mem, head);
                    }
                }
            }
        }
        mem.write_u32(self.phys(self.hcca + 0x80), u32::from(self.frame));
        if self.done != 0 && self.interrupt_status & INT_WDH == 0 {
            mem.write_u32(self.phys(self.hcca + 0x84), self.done);
            self.done = 0;
            self.done_batches += 1;
            self.interrupt_status |= INT_WDH;
        }
        self.interrupt_status |= INT_SF;
    }

    fn walk_list(&mut self, mem: &mut dyn GuestMemory, head: u32) {
        let mut ed = head & !0xF;
        let mut guard = 0;
        while ed != 0 && guard < 64 {
            guard += 1;
            let (Some(d0), Some(tail), Some(head_p), Some(next)) =
                (mem.read_u32(self.phys(ed)), mem.read_u32(self.phys(ed + 4)), mem.read_u32(self.phys(ed + 8)), mem.read_u32(self.phys(ed + 12)))
            else {
                break;
            };
            let skip = d0 & (1 << 14) != 0;
            let halted = head_p & 1 != 0;
            if !skip && !halted {
                self.run_endpoint(mem, ed, d0, tail & !0xF, head_p & !0xF);
            }
            ed = next & !0xF;
        }
    }

    fn run_endpoint(&mut self, mem: &mut dyn GuestMemory, ed: u32, d0: u32, tail: u32, mut td: u32) {
        let address = (d0 & 0x7F) as u8;
        let endpoint = ((d0 >> 7) & 0xF) as u8;
        let direction = (d0 >> 11) & 3; // 0 take it from the TD, 1 OUT, 2 IN
        let mut budget = 16;
        while td != tail && td != 0 && budget > 0 {
            budget -= 1;
            let (Some(t0), Some(cbp), Some(next_td), Some(be)) =
                (mem.read_u32(self.phys(td)), mem.read_u32(self.phys(td + 4)), mem.read_u32(self.phys(td + 8)), mem.read_u32(self.phys(td + 12)))
            else {
                return;
            };
            let this = td;
            let next = next_td & !0xF;
            if self.requests.len() < 30 {
                self.requests.push(format!("  ED {ed:#x} d0={d0:#x} tail={tail:#x}; TD {this:#x}: {t0:#010x} cbp={cbp:#x} next={next_td:#x} be={be:#x}"));
            }
            let dp = match direction {
                1 => 1,
                2 => 2,
                _ => (t0 >> 19) & 3,
            };
            let length = if cbp == 0 { 0 } else { (be.wrapping_sub(cbp) + 1) as usize };
            match dp {
                0 => {
                    let mut setup = [0u8; 8];
                    mem.read(self.phys(cbp), &mut setup);
                    match self.control_request(address, &setup) {
                        Some(data) => {
                            self.pending_in.insert(address, data);
                        }
                        None => {
                            self.retire(mem, ed, this, next, 4); // STALL
                            return;
                        }
                    }
                }
                2 if endpoint == 0 => {
                    let pending = self.pending_in.entry(address).or_default();
                    let n = length.min(pending.len());
                    let bytes: Vec<u8> = pending.drain(..n).collect();
                    if n > 0 {
                        mem.write(self.phys(cbp), &bytes);
                    }
                    if n < length && length > 0 {
                        // A short packet: the device had less than the buffer holds. With the
                        // rounding bit (18) set that is fine; without it the controller reports
                        // a data underrun and halts the endpoint, leaving the buffer pointer
                        // where the data stopped.
                        let rounding = t0 & (1 << 18) != 0;
                        let cc = if rounding { 0 } else { 9 };
                        self.retire_short(mem, ed, this, next, cc, cbp + n as u32);
                        return;
                    }
                }
                1 if endpoint == 0 => {} // control OUT data or the status stage
                2 => {
                    let reply = self.place_of(address).and_then(|p| self.device_at(p)).and_then(|d| d.interrupt_in(endpoint));
                    match reply {
                        Some(data) => {
                            let n = length.min(data.len());
                            mem.write(self.phys(cbp), &data[..n]);
                            if self.requests.len() < 120 {
                                self.requests.push(format!("interrupt IN addr {address} ep {endpoint}: {:02x?}", &data[..n]));
                            }
                        }
                        None => return, // NAK: try again next frame
                    }
                }
                _ => {
                    let mut data = vec![0u8; length];
                    mem.read(self.phys(cbp), &mut data);
                    if let Some(d) = self.place_of(address).and_then(|p| self.device_at(p)) {
                        d.out(endpoint, &data);
                    }
                }
            }
            self.transfers += 1;
            self.retire(mem, ed, this, next, 0);
            td = next;
        }
    }

    /// Like [`Ohci::retire`] for a transfer that stopped early: the buffer pointer keeps its position.
    fn retire_short(&mut self, mem: &mut dyn GuestMemory, ed: u32, td: u32, next_td: u32, cc: u32, cbp: u32) {
        self.retire(mem, ed, td, next_td, cc);
        mem.write_u32(self.phys(td + 4), cbp);
    }

    /// Marks a TD finished with condition code `cc`, moves the ED past it and queues it as done.
    fn retire(&mut self, mem: &mut dyn GuestMemory, ed: u32, td: u32, next_td: u32, cc: u32) {
        if let Some(t0) = mem.read_u32(self.phys(td)) {
            mem.write_u32(self.phys(td), (t0 & 0x0FFF_FFFF) | (cc << 28));
        }
        mem.write_u32(self.phys(td + 4), 0); // current buffer pointer 0: the whole buffer was used
        let flags = mem.read_u32(self.phys(ed + 8)).unwrap_or(0) & 2; // keep the data-toggle carry
        mem.write_u32(self.phys(ed + 8), next_td | flags | u32::from(cc != 0)); // a failed transfer halts the endpoint
        mem.write_u32(self.phys(td + 8), self.done); // link into the done queue
        self.done = td;
    }

    fn control_request(&mut self, address: u8, setup: &[u8; 8]) -> Option<Vec<u8>> {
        let reply = if setup[0] == 0x00 && setup[1] == 5 {
            // SET_ADDRESS: the device at the default address takes the new one.
            if let Some(place) = self.default_slot.take() {
                self.attached.push((setup[2], place));
            }
            Some(Vec::new())
        } else {
            let place = self.place_of(address);
            let reply = place.and_then(|p| self.device_at(p)).and_then(|d| d.control(setup, &[]));
            // A hub that just reset one of its downstream ports leaves that device at address 0.
            if let Some(place) = place {
                if let Some(port) = self.device_at(place).and_then(|d| d.last_reset_port()) {
                    self.default_slot = Some(Place { root: place.root, hub_port: Some(port) });
                    self.attached.retain(|(_, p)| *p != Place { root: place.root, hub_port: Some(port) });
                }
            }
            reply
        };
        if self.requests.len() < 80 {
            self.requests.push(format!("addr {address}: {setup:02x?} -> {}", reply.as_ref().map_or("STALL".to_string(), |r| format!("{} bytes", r.len()))));
        }
        reply
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::FlatMemory;

    fn put(mem: &mut FlatMemory, at: u32, words: &[u32]) {
        for (i, w) in words.iter().enumerate() {
            mem.write_u32(RAM + at + 4 * i as u32, *w);
        }
    }

    #[test]
    fn a_pad_report_has_the_documented_layout() {
        let pad = Pad { buttons: 0x10, analog: [255, 0, 0, 0, 0, 0], left_trigger: 7, right_trigger: 9, left_stick: (-1, 2), right_stick: (3, -4) };
        let r = pad.report();
        assert_eq!(r.len(), 20);
        assert_eq!((r[0], r[1], r[2]), (0, 20, 0x10));
        assert_eq!((r[4], r[10], r[11]), (255, 7, 9));
        assert_eq!(i16::from_le_bytes([r[12], r[13]]), -1);
        assert_eq!(i16::from_le_bytes([r[18], r[19]]), -4);
    }

    /// Drives one control transfer on the control list: setup, in-data, status.
    #[test]
    fn a_get_descriptor_request_is_answered_through_the_lists() {
        let mut mem = FlatMemory::new(RAM, 0x4000);
        let mut hc = Ohci::new(true);
        hc.hcca = 0x100;
        hc.control = (2 << 6) | (1 << 4); // operational, control list on
        hc.control_head = 0x200;
        hc.port_status[0] |= CCS;
        hc.write_port(0, PRS); // the host resets the port: the hub is now at address 0
        // ED at 0x200: address 0, endpoint 0, direction from TD, max packet 64; tail 0x300, head 0x240.
        put(&mut mem, 0x200, &[(64 << 16), 0x300, 0x240, 0]);
        // setup TD at 0x240 -> in TD at 0x260 -> status TD at 0x280 -> (tail 0x300)
        put(&mut mem, 0x240, &[0, 0x1000, 0x260, 0x1007]);
        put(&mut mem, 0x260, &[2 << 19, 0x1010, 0x280, 0x1021]);
        put(&mut mem, 0x280, &[1 << 19, 0, 0x300, 0]);
        // the setup packet: GET_DESCRIPTOR(device), 18 bytes
        for (i, b) in [0x80u8, 6, 0, 1, 0, 0, 18, 0].iter().enumerate() {
            mem.write(RAM + 0x1000 + i as u32, &[*b]);
        }
        hc.process(&mut mem);
        let mut got = [0u8; 18];
        mem.read(RAM + 0x1010, &mut got);
        assert_eq!(got[0], 18);
        assert_eq!(got[1], 1);
        assert_eq!((got[4], got[7]), (0, 8), "the gamepad: no device class, 8-byte control packets");
        assert_eq!(mem.read_u32(RAM + 0x208).map(|v| v & !0xF), Some(0x300), "the ED advanced to its tail");
        assert_eq!(mem.read_u32(RAM + 0x184).map(|v| v & !0xF), Some(0x280), "the newest finished TD heads the done queue");
        assert!(hc.interrupt_status & INT_WDH != 0);
    }

    #[test]
    fn a_reset_port_reports_a_reset_change_and_a_stall_is_reported_as_one() {
        let mut hc = Ohci::new(true);
        assert!(hc.port_status[0] & CCS != 0 && hc.port_status[0] & CSC != 0);
        hc.write_port(0, CSC); // acknowledge the connect change
        assert_eq!(hc.port_status[0] & CSC, 0);
        hc.write_port(0, PRS);
        assert!(hc.port_status[0] & PRSC != 0 && hc.port_status[0] & PES != 0);
    }
}
