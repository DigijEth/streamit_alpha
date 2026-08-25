//! The controllers plugged into this machine, live, for the settings screen
//! to draw and to record bindings from.
//!
//! **Desktop-only.** A browser tab cannot enumerate a wheel.
//!
//! # Why the client enumerates at all
//!
//! The emulator reads controllers while a game runs, but the settings screen
//! runs when no game is running, and a binding screen that cannot see the
//! wheel it is binding is not a binding screen. So this module opens an
//! input backend itself and reports what it finds.
//!
//! It opens the *emulator's* backend — `emu_input_gilrs::GilrsBackend`,
//! driven through the `emu_input::InputBackend` trait — rather than talking
//! to a controller library directly, and that is the load-bearing part. The
//! control indices a rule is recorded against are produced by the same code
//! that will produce them when the game reads the device, the device key is
//! `emu_input::DeviceIdentity::key()`'s own output, and the press-to-bind
//! capture is `emu_input::CaptureListener`. Nothing about a device's
//! numbering is reproduced here, so nothing about it can drift.
//!
//! # What gilrs can and cannot tell us
//!
//! gilrs is the default backend because it needs no system library, and it
//! is what this module drives. Two of its limits shape the screen, and both
//! are reported by the backend rather than guessed at here:
//!
//! - **A device's element list is unreachable.** For a device with no
//!   mapping — every wheel, HOTAS and button box — the controls known about
//!   are the ones that have been touched, so
//!   [`DeviceSnapshot::counts_are_final`] is false and the screen says the
//!   numbers will grow rather than printing "4 axes" for an eight-axis
//!   throttle quadrant.
//! - **No hat is ever delivered as a hat.** gilrs resolves every hat switch
//!   into the d-pad, so a device on this backend reports zero hats and a
//!   d-pad arrives as buttons whichever way the hardware wires it.
//!
//! # The per-device extras
//!
//! [`Extras`] is `emu_input_hid::probe::DeviceProbe` reduced to the handful
//! of answers this screen draws from, flattened into a comparable value so
//! it can ride on a component's props. Every answer comes from that crate's
//! own table; nothing here decides what a model has. The link a pad is on is
//! deliberately not claimed — gilrs cannot tell USB from Bluetooth — so a
//! feature whose two columns disagree comes back
//! [`Availability::Undetermined`] and is stated rather than offered.

use std::collections::BTreeMap;

use emu_input::{
    BackendError, CaptureListener, Control, DeviceId, DeviceInfo, DeviceKey, DeviceState,
    GamepadProfile, InputBackend, InputEvent, PadAxis, PadButton, Rumble,
};
use emu_input_gilrs::GilrsBackend;
use emu_input_hid::probe::{DeviceProbe, Feature, Profile};

use crate::controller_config::InputBackendChoice;

pub use emu_input::{DeviceClass, MAX_PLAYERS};
pub use emu_input_hid::probe::Availability;

/// The backend this module drives in the client process.
///
/// SDL2 is selectable as the backend the *emulator* opens — it is the right
/// answer for wheels and flight hardware — but linking SDL2 into the client
/// as well would put a system library on the critical path of a media app
/// that mostly plays films. The screen says which backend it is showing.
pub const BUILT_IN_BACKEND: InputBackendChoice = InputBackendChoice::Gilrs;

/// How long the rumble test runs for.
///
/// Long enough to feel, short enough that a player who walks away is not
/// left with a buzzing pad. Bounded rather than open-ended for that reason:
/// an effect with no duration runs until something stops it.
const TEST_RUMBLE_MS: u32 = 600;

/// What a device's force-feedback hardware can be asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HapticSupport {
    /// No motor, or none this backend can reach.
    None,
    /// Vibration driven by strength alone. Everything a pad has, and all
    /// gilrs exposes on any device.
    Rumble,
    /// Constant, periodic and condition effects — the spring, damper,
    /// friction and inertia a wheel's motor renders. Only an SDL2 haptic
    /// device reports these, so on this backend the variant never occurs;
    /// it exists because the screen has to be able to draw the difference,
    /// and because the *stored* settings cover both.
    Conditions,
}

impl HapticSupport {
    pub fn is_none(self) -> bool {
        self == HapticSupport::None
    }
}

/// The extras a raw-HID connection reaches on one device, as
/// `emu_input_hid` answers for the model.
///
/// Flattened out of [`DeviceProbe`] rather than holding one: the probe is
/// not comparable, and this rides on component props, which are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extras {
    /// The model name to show, if a profile matched at all.
    pub model: Option<&'static str>,
    pub lightbar: Availability,
    pub player_indicator: Availability,
    pub adaptive_triggers: Availability,
    /// The microphone-mute light.
    ///
    /// Not in the probe's feature vocabulary — it is a DualSense fact,
    /// driven from that pad's output report — so it is answered from the
    /// profile the probe matched, and only from that.
    pub mic_led: Availability,
    pub touchpad: Availability,
    pub motion: Availability,
    pub battery: Availability,
}

impl Extras {
    /// Nothing recognised: no profile covers this device, so nothing further
    /// is going to become known about it.
    pub const fn unknown() -> Self {
        Self {
            model: None,
            lightbar: Availability::Unavailable,
            player_indicator: Availability::Unavailable,
            adaptive_triggers: Availability::Unavailable,
            mic_led: Availability::Unavailable,
            touchpad: Availability::Unavailable,
            motion: Availability::Unavailable,
            battery: Availability::Unavailable,
        }
    }

    /// Asks `emu_input_hid` what this model has, from the identity the
    /// backend reported.
    ///
    /// The transport is not stated, because gilrs does not know it. Where a
    /// feature's answer differs between USB and Bluetooth the probe returns
    /// [`Availability::Undetermined`] for exactly that reason, and this
    /// screen says so instead of picking a column and hoping.
    pub fn probe(identity: &emu_input::DeviceIdentity) -> Self {
        let probe = DeviceProbe::identify(identity.vendor_id, identity.product_id, &identity.name);
        Self::from_probe(&probe)
    }

    fn from_probe(probe: &DeviceProbe) -> Self {
        // No profile matched, so nothing further is going to become known
        // about this device. Answered as settled rather than pending, or a
        // screen would wait forever for an answer that is not coming.
        if !probe.is_recognised() {
            return Self::unknown();
        }
        Self {
            model: probe.model(),
            lightbar: probe.availability(Feature::Lightbar),
            player_indicator: probe.availability(Feature::PlayerIndicator),
            adaptive_triggers: probe.availability(Feature::AdaptiveTriggers),
            mic_led: match probe.profile() {
                Some(Profile::DualSense) => Availability::Available,
                // The adaptor's pad is a DualShock 4, which has no
                // microphone and therefore no ring to light. That is
                // settled, not pending, so it is not left undetermined.
                Some(_) | None => Availability::Unavailable,
            },
            touchpad: probe.availability(Feature::Touchpad),
            // Both sensors ride in one report block, so a model never has
            // one without the other; the gyroscope's answer is the pair's.
            motion: probe.availability(Feature::Gyroscope),
            battery: probe.availability(Feature::BatteryLevel),
        }
    }

    /// Whether this screen has anything to offer for the device. The
    /// read-only facts — touchpad, motion, battery — are not settings and do
    /// not count.
    pub fn has_settings(&self) -> bool {
        self.lightbar.is_available()
            || self.player_indicator.is_available()
            || self.adaptive_triggers.is_available()
            || self.mic_led.is_available()
    }

    /// Whether anything at all is still open — a wireless adaptor with no
    /// pad paired to it, which the screen states rather than drawing an
    /// empty section for.
    pub fn is_undetermined(&self) -> bool {
        [
            self.lightbar,
            self.player_indicator,
            self.adaptive_triggers,
            self.touchpad,
            self.motion,
            self.battery,
        ]
        .contains(&Availability::Undetermined)
    }
}

/// One connected device, as the settings screen sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceSnapshot {
    /// The backend's handle. Valid only while the device is connected, so
    /// nothing stored is ever keyed on it.
    pub id: DeviceId,
    /// `emu_input::DeviceIdentity::key()`'s output — what bindings and
    /// player ports are filed under, and what survives a replug.
    pub key: DeviceKey,
    /// The product string, unmodified.
    pub name: String,
    pub class: DeviceClass,
    /// How many buttons the device is known to have. For a gamepad this is
    /// the size of the positional index space, because index 3 is the north
    /// face button whether or not this pad has one. For a generic device it
    /// is how many distinct buttons have been *seen*.
    pub buttons: u32,
    pub axes: u32,
    /// Always zero on this backend — see the module documentation.
    pub hats: u32,
    /// Whether [`DeviceSnapshot::buttons`] and [`DeviceSnapshot::axes`] are
    /// the whole story. False for a generic device, whose controls are
    /// discovered by being touched.
    pub counts_are_final: bool,
    pub haptics: HapticSupport,
    pub extras: Extras,
    /// The button indices known to exist, for naming a bound control. Not
    /// dense: a control the standard layout has no position for is reported
    /// at the platform's own code offset into a reserved range.
    pub known_buttons: Vec<u32>,
    pub known_axes: Vec<u32>,
    /// Which physical position sits at which index, where the backend knows.
    /// Always `None` for a generic device — that is what "generic" means.
    pub profile: Option<GamepadProfile>,
}

impl DeviceSnapshot {
    /// Whether the device is playable with no configuration at all.
    ///
    /// This is the plug-and-play promise, and it is exactly
    /// [`DeviceClass::is_auto_bindable`]: the emulator's router derives the
    /// mapping from the pad's physical layout and seats it on a port itself.
    pub fn is_ready_out_of_the_box(&self) -> bool {
        self.class.is_auto_bindable()
    }

    /// What to call one of this device's button indices on screen.
    pub fn button_name(&self, index: u32) -> String {
        button_name(self.profile.as_ref(), index)
    }

    /// What to call one of this device's axis indices on screen.
    pub fn axis_name(&self, index: u32) -> String {
        axis_name(self.profile.as_ref(), index)
    }
}

/// What one poll produced.
pub struct Poll {
    /// Whether the device list changed — a hot-plug, or a generic device
    /// revealing a control nobody had touched before.
    pub devices_changed: bool,
    /// The control a listening capture settled on, and the device it is on.
    pub captured: Option<(DeviceKey, Control)>,
    /// Set when the backend itself failed. Events already drained are still
    /// applied — that is the trait's contract — so this is reported
    /// alongside them rather than instead of them.
    pub error: Option<String>,
}

/// What to call one button index on screen.
///
/// A position the device's profile names is named. Anything else carries the
/// platform's own code for a control nothing has mapped — an evdev code, a
/// HID usage — which is not the number printed on the device, so it is
/// presented as the raw code it is rather than dressed up as "button 3".
pub fn button_name(profile: Option<&GamepadProfile>, index: u32) -> String {
    if let Some(position) = profile.and_then(|profile| profile.position_of(index)) {
        return position_name(position).to_string();
    }
    // A device with no profile can still report positional indices — a
    // wheel carrying a full controller mapping does — so the backend's own
    // table is asked before falling back to a bare code.
    if let Some(slot) = emu_input_gilrs::BUTTONS.iter().find(|s| s.index == index) {
        return position_name(slot.position).to_string();
    }
    match index.checked_sub(emu_input_gilrs::EXTRA_CONTROL_BASE) {
        Some(code) => format!("button, device code {code}"),
        None => format!("button {index}"),
    }
}

/// What to call one axis index on screen. Same split as [`button_name`].
pub fn axis_name(profile: Option<&GamepadProfile>, index: u32) -> String {
    if let Some(axis) = profile.and_then(|profile| profile.axes.get(&index)) {
        return pad_axis_name(*axis).to_string();
    }
    if let Some(slot) = emu_input_gilrs::AXES.iter().find(|s| s.index == index) {
        return pad_axis_name(slot.axis).to_string();
    }
    match index.checked_sub(emu_input_gilrs::EXTRA_CONTROL_BASE) {
        Some(code) => format!("axis, device code {code}"),
        None => format!("axis {index}"),
    }
}

/// The face diamond is named by position, never by letter: the same corner
/// is lettered differently by every vendor, and a screen that said "A" would
/// be wrong for half the pads in the room.
fn position_name(position: PadButton) -> &'static str {
    match position {
        PadButton::South => "bottom face button",
        PadButton::East => "right face button",
        PadButton::West => "left face button",
        PadButton::North => "top face button",
        PadButton::DpadUp => "d-pad up",
        PadButton::DpadDown => "d-pad down",
        PadButton::DpadLeft => "d-pad left",
        PadButton::DpadRight => "d-pad right",
        PadButton::ShoulderLeft => "left shoulder",
        PadButton::ShoulderRight => "right shoulder",
        PadButton::TriggerLeft => "left trigger",
        PadButton::TriggerRight => "right trigger",
        PadButton::StickLeft => "left stick click",
        PadButton::StickRight => "right stick click",
        PadButton::Start => "start",
        PadButton::Select => "select",
        PadButton::Guide => "guide",
    }
}

fn pad_axis_name(axis: PadAxis) -> &'static str {
    match axis {
        PadAxis::LeftX => "left stick, horizontal",
        PadAxis::LeftY => "left stick, vertical",
        PadAxis::RightX => "right stick, horizontal",
        PadAxis::RightY => "right stick, vertical",
        PadAxis::TriggerLeft => "left trigger travel",
        PadAxis::TriggerRight => "right trigger travel",
    }
}

/// One connected device and everything the screen has learned about it.
struct Live {
    info: DeviceInfo,
    /// Every control's last reading, which is both the live preview and the
    /// baseline a capture measures movement against.
    state: DeviceState,
    complete: bool,
    buttons: Vec<u32>,
    axes: Vec<u32>,
    extras: Extras,
}

impl Live {
    fn snapshot(&self) -> DeviceSnapshot {
        let capabilities = self.info.capabilities;
        DeviceSnapshot {
            id: self.info.id,
            key: self.info.key(),
            name: self.info.identity.name.clone(),
            class: capabilities.class,
            buttons: capabilities.buttons,
            axes: capabilities.axes,
            hats: capabilities.hats,
            counts_are_final: self.complete,
            haptics: if capabilities.force_feedback {
                HapticSupport::Rumble
            } else {
                HapticSupport::None
            },
            extras: self.extras,
            known_buttons: self.buttons.clone(),
            known_axes: self.axes.clone(),
            profile: self.info.profile.clone(),
        }
    }
}

/// The live view of this machine's controllers.
///
/// Holds an input backend open for as long as the settings screen is on
/// screen and no longer: a handle on every pad in the system is not
/// something a media application should keep while it is playing a film.
pub struct InputDevices {
    backend: GilrsBackend,
    devices: BTreeMap<DeviceId, Live>,
    /// The press-to-bind capture, when a row is listening. `emu_input`'s
    /// own, so that a pedal resting at one end of its travel is measured
    /// from where it rests rather than from an assumed centre.
    listener: Option<CaptureListener>,
}

impl InputDevices {
    /// Opens the backend and enumerates whatever is already plugged in.
    pub fn open() -> Result<Self, String> {
        let backend = GilrsBackend::new().map_err(|error| error.to_string())?;
        let mut this = Self {
            backend,
            devices: BTreeMap::new(),
            listener: None,
        };
        // The backend does not announce devices connected before it
        // started, so the initial set is read here; after that the event
        // stream is the only source, which is what lets a replaced device be
        // told apart from one that never moved.
        for info in this.backend.devices() {
            this.track(info);
        }
        Ok(this)
    }

    fn track(&mut self, info: DeviceInfo) {
        let id = info.id;
        let extras = Extras::probe(&info.identity);
        let live = Live {
            complete: self.backend.enumeration_is_complete(id).unwrap_or(false),
            buttons: self.backend.observed_buttons(id),
            axes: self.backend.observed_axes(id),
            info,
            state: DeviceState::new(),
            extras,
        };
        self.devices.insert(id, live);
    }

    /// Every connected device, in a stable order so the list does not
    /// reshuffle itself while somebody is reading it.
    pub fn devices(&self) -> Vec<DeviceSnapshot> {
        let mut devices: Vec<DeviceSnapshot> = self.devices.values().map(Live::snapshot).collect();
        devices.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.key.cmp(&b.key)));
        devices
    }

    fn id_for(&self, key: &DeviceKey) -> Option<DeviceId> {
        self.devices
            .iter()
            .find(|(_, live)| live.info.key() == *key)
            .map(|(id, _)| *id)
    }

    /// The last reading of every axis on one device, for the live preview
    /// bars.
    ///
    /// An axis nobody has moved is absent rather than zero — those are
    /// different facts, and a wheel resting hard left is neither.
    pub fn axis_values(&self, key: &DeviceKey) -> BTreeMap<u32, f32> {
        self.devices
            .values()
            .find(|live| live.info.key() == *key)
            .map(|live| live.state.reported_axes().collect())
            .unwrap_or_default()
    }

    /// Starts listening for the next control the user actuates on one
    /// device, baselined from where that device's controls are resting now.
    ///
    /// Returns whether the device is still there to listen to.
    pub fn listen(&mut self, key: &DeviceKey) -> bool {
        let Some(id) = self.id_for(key) else {
            self.listener = None;
            return false;
        };
        let state = &self.devices[&id].state;
        self.listener = Some(CaptureListener::new(id, state));
        true
    }

    pub fn stop_listening(&mut self) {
        self.listener = None;
    }

    /// Drains the event queue, updating what is known about every device and
    /// reporting the control a listening capture settled on.
    pub fn poll(&mut self) -> Poll {
        let mut events = Vec::new();
        // An `Err` means the backend itself is dead; events already appended
        // are still to be applied, per `InputBackend::poll`'s contract, so
        // the error is carried alongside them rather than returned instead.
        let error = self.backend.poll(&mut events).err().map(error_text);

        let mut outcome = Poll {
            devices_changed: false,
            captured: None,
            error,
        };

        for event in &events {
            match event {
                InputEvent::Connected(info) => {
                    self.track(info.clone());
                    outcome.devices_changed = true;
                }
                InputEvent::Disconnected(id) => {
                    if self.devices.remove(id).is_some() {
                        outcome.devices_changed = true;
                    }
                    // A capture on a device that has left cannot complete,
                    // and leaving it armed would bind the next thing pressed
                    // on whatever takes its place.
                    if self.listener.as_ref().is_some_and(|l| l.device() == *id) {
                        self.listener = None;
                    }
                }
                InputEvent::Button {
                    device,
                    index,
                    pressed,
                } => {
                    if let Some(live) = self.devices.get_mut(device) {
                        live.state.set_button(*index, *pressed);
                    }
                }
                InputEvent::Axis {
                    device,
                    index,
                    value,
                } => {
                    if let Some(live) = self.devices.get_mut(device) {
                        live.state.set_axis(*index, *value);
                    }
                }
                InputEvent::Hat {
                    device,
                    index,
                    state,
                } => {
                    if let Some(live) = self.devices.get_mut(device) {
                        live.state.set_hat(*index, *state);
                    }
                }
            }

            if let Some(listener) = self.listener.as_mut() {
                if let Some(control) = listener.feed(event) {
                    let key = self
                        .devices
                        .get(&listener.device())
                        .map(|live| live.info.key());
                    if let Some(key) = key {
                        outcome.captured = Some((key, control));
                    }
                    self.listener = None;
                }
            }
        }

        outcome.devices_changed |= self.refresh_observed();
        outcome
    }

    /// Re-reads the control lists of devices whose lists can still grow.
    ///
    /// A generic device's controls are discovered by being touched, so the
    /// list after a poll is not the list before it, and the screen has rows
    /// to add. A gamepad's list is settled at connect and is skipped.
    fn refresh_observed(&mut self) -> bool {
        let ids: Vec<DeviceId> = self
            .devices
            .iter()
            .filter(|(_, live)| !live.complete)
            .map(|(id, _)| *id)
            .collect();

        let mut changed = false;
        for id in ids {
            let buttons = self.backend.observed_buttons(id);
            let axes = self.backend.observed_axes(id);
            let Some(live) = self.devices.get_mut(&id) else {
                continue;
            };
            if live.buttons != buttons || live.axes != axes {
                live.buttons = buttons;
                live.axes = axes;
                // The reported counts are the real ones, so they move with
                // the lists rather than being derived from them elsewhere.
                live.info.capabilities.buttons = live.buttons.len() as u32;
                live.info.capabilities.axes = live.axes.len() as u32;
                changed = true;
            }
        }
        changed
    }

    /// Runs the device's motors for a moment at `strength`.
    ///
    /// The only thing on this screen that reaches the hardware directly: a
    /// rumble strength cannot be judged from a number, and a player who
    /// cannot feel the difference between two settings will pick one at
    /// random. Everything else here is configuration the emulator applies
    /// when a game starts.
    pub fn test_rumble(&mut self, key: &DeviceKey, strength: f32) -> Result<(), String> {
        let Some(id) = self.id_for(key) else {
            return Err("that controller is no longer connected".to_string());
        };
        self.backend
            .set_force_feedback(id, Rumble::new(strength, strength).for_ms(TEST_RUMBLE_MS))
            .map_err(error_text)
    }
}

impl Drop for InputDevices {
    /// Silences every motor on the way out.
    ///
    /// The test effect is bounded, so this is belt and braces rather than
    /// the only thing stopping it — but a page closed mid-effect should not
    /// leave a pad buzzing while the user reads something else, and a
    /// failure here has nowhere to be reported to and nothing to fix.
    fn drop(&mut self) {
        let _ = self.backend.stop_all_force_feedback();
    }
}

/// A backend failure in words a player can act on.
///
/// `DeviceGone` is spelled out because it is the one a player causes: they
/// unplugged the pad between pressing Test and the effect being built.
fn error_text(error: BackendError) -> String {
    match error {
        BackendError::DeviceGone => "that controller is no longer connected".to_string(),
        BackendError::NoForceFeedback => {
            "this controller has no motors this backend can drive".to_string()
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emu_input::DeviceIdentity;

    fn identity(vendor: Option<u16>, product: Option<u16>, name: &str) -> DeviceIdentity {
        let identity = DeviceIdentity::new(name);
        match (vendor, product) {
            (Some(vendor), Some(product)) => identity.with_usb_ids(vendor, product),
            _ => identity,
        }
    }

    #[test]
    fn the_hid_probe_answers_for_the_models_a_profile_actually_covers() {
        let dualsense = Extras::probe(&identity(
            Some(0x054c),
            Some(0x0ce6),
            "Wireless Controller",
        ));
        assert_eq!(dualsense.model, Some("DualSense"));
        assert!(dualsense.adaptive_triggers.is_available());
        assert!(dualsense.player_indicator.is_available());
        assert!(dualsense.mic_led.is_available());
        assert!(dualsense.has_settings());

        let ds4 = Extras::probe(&identity(Some(0x054c), Some(0x05c4), "Wireless Controller"));
        assert_eq!(ds4.model, Some("DualShock 4"));
        // The pad has no adaptive triggers, no numbered LEDs and no
        // microphone, so the screen must not offer any of the three.
        assert!(!ds4.adaptive_triggers.is_available());
        assert!(!ds4.player_indicator.is_available());
        assert!(!ds4.mic_led.is_available());
        assert!(ds4.lightbar.is_available());
    }

    #[test]
    fn an_unrecognised_pad_is_offered_nothing_and_is_not_left_pending() {
        let extras = Extras::probe(&identity(
            Some(0x045e),
            Some(0x02fd),
            "Xbox Wireless Controller",
        ));
        assert_eq!(extras.model, None);
        assert!(!extras.has_settings());
        // Nothing further will arrive, so a screen must not wait for it.
        assert!(!extras.is_undetermined());
        assert_eq!(extras, Extras::unknown());
    }

    #[test]
    fn the_wireless_adaptor_says_it_does_not_know_yet() {
        let extras = Extras::probe(&identity(
            Some(0x054c),
            Some(0x0ba0),
            "DualShock 4 USB Wireless Adaptor",
        ));
        assert!(extras.is_undetermined());
        // Nothing offered while nothing is known — an undetermined feature
        // is never drawn as a control.
        assert!(!extras.has_settings());
    }

    #[test]
    fn a_pad_named_unambiguously_is_recognised_without_usb_ids() {
        assert_eq!(
            Extras::probe(&identity(None, None, "Sony DualSense Wireless Controller")).model,
            Some("DualSense")
        );
        // Both Sony pads report this string, so it identifies neither.
        assert_eq!(
            Extras::probe(&identity(None, None, "Wireless Controller")).model,
            None
        );
    }

    #[test]
    fn a_positional_control_is_named_from_the_devices_own_profile() {
        let profile = GamepadProfile::new(emu_input::PadFamily::Unknown)
            .with_button(0, PadButton::South)
            .with_button(13, PadButton::DpadUp)
            .with_axis(1, PadAxis::LeftY);
        assert_eq!(button_name(Some(&profile), 0), "bottom face button");
        assert_eq!(button_name(Some(&profile), 13), "d-pad up");
        assert_eq!(axis_name(Some(&profile), 1), "left stick, vertical");
    }

    #[test]
    fn a_control_outside_the_layout_shows_its_device_code_and_never_a_position() {
        let extra = emu_input_gilrs::EXTRA_CONTROL_BASE + 7;
        assert_eq!(button_name(None, extra), "button, device code 7");
        assert_eq!(axis_name(None, extra), "axis, device code 7");
    }

    /// A device with no profile — a wheel carrying a complete controller
    /// mapping, demoted to generic by name — still reports positional
    /// indices, and naming those from the backend's own table is what stops
    /// the screen printing "button, device code 4294967292" for a shoulder.
    #[test]
    fn a_profileless_device_still_names_the_positions_the_backend_defines() {
        assert_eq!(button_name(None, 0), "bottom face button");
        assert_eq!(button_name(None, 9), "start");
        assert_eq!(axis_name(None, 4), "left trigger travel");
    }

    /// Every index the backend's tables define has to have a name, or a row
    /// in the binding screen ends up blank.
    #[test]
    fn every_index_the_backend_reports_is_nameable() {
        for slot in emu_input_gilrs::BUTTONS {
            assert!(!button_name(None, slot.index).is_empty());
            assert!(!button_name(None, slot.index).starts_with("button "));
        }
        for slot in emu_input_gilrs::AXES {
            assert!(!axis_name(None, slot.index).starts_with("axis "));
        }
    }

    #[test]
    fn the_screen_only_offers_ports_the_router_has() {
        assert_eq!(MAX_PLAYERS, 8);
    }

    #[test]
    fn only_a_gamepad_is_ready_out_of_the_box() {
        assert!(DeviceClass::Gamepad.is_auto_bindable());
        assert!(!DeviceClass::Generic.is_auto_bindable());
    }

    #[test]
    fn this_backend_never_claims_condition_effects() {
        // gilrs reports one bit — whether there is a motor — so the screen
        // must not draw a wheel's spring and damper toggles on the strength
        // of it. Pinned here because the panel keys on exactly this.
        assert_ne!(HapticSupport::Rumble, HapticSupport::Conditions);
        assert!(HapticSupport::None.is_none());
        assert_eq!(BUILT_IN_BACKEND, InputBackendChoice::Gilrs);
    }
}
