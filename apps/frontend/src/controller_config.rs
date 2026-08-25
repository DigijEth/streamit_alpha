//! Controller configuration for this desktop install: which input backend
//! drives the emulator, what every physical control on a wheel or a flight
//! stick does, how much force feedback each device gets, and the per-device
//! extras a raw-HID connection can reach.
//!
//! **Desktop-only**, like `crate::client_prefs` beside it and for the same
//! reason: emulation runs in the desktop app, so a browser tab has no
//! controller to configure and no file to configure it in.
//!
//! # The binding vocabulary is not ours to define
//!
//! [`Binding`], [`DeviceBinding`], [`BindingConfig`] and everything they
//! carry are re-exported from `emu_input`, the crate the emulator itself
//! binds with. The settings screen and the emulator are two processes
//! reading one file, so this module stores the emulator's own types and
//! `controllers.json` is `serde_json` over them directly. A shape convenient
//! for the UI would need a translation step on the way in and out, and a
//! translation step is where a deadzone silently becomes a saturation.
//!
//! What this module adds is only what those types leave to the caller:
//! the screen labels (`emu_input` deliberately carries no user-facing
//! prose), a handful of edit helpers over [`DeviceBinding`], and the
//! settings below that have no counterpart there at all.
//!
//! # What has no counterpart in the input crates
//!
//! [`ForceFeedbackSettings`], [`TriggerEffect`], [`Rgb`] and
//! [`HidExtraSettings`] are *stored preferences*; `emu_input` and
//! `emu_input_hid` take *commands* — a `Rumble`, a trigger effect to write
//! to the pad right now — and neither is serialisable. So the stored form is
//! defined here, in the ranges the hardware actually takes, and converted at
//! the point of use: [`TriggerEffect::to_hid`] and [`Rgb::to_hid`] produce
//! the input crate's own types, and the tests at the bottom of this file put
//! every preset this screen offers through that crate's validator, so a
//! setting a player can pick is a setting the pad accepts.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

// The emulator's binding vocabulary, stored verbatim. Re-exported so that
// the page above imports one module rather than reaching into `emu_input`
// alongside this one and leaving the reader to work out which half of the
// configuration lives where.
pub use emu_input::{
    AnalogAxis, AxisHalf, AxisTransform, Binding, BindingConfig, Curve, DeviceBinding, DeviceKey,
    Digital, HatDirection, RetroButton,
};

/// Which platform input library the emulator opens.
///
/// Not a cosmetic preference: the two libraries enumerate the same hardware
/// differently, so a binding recorded under one does not describe the other.
/// They do not collide in the stored file — the device keys differ too (SDL
/// reports a joystick GUID, gilrs reports USB ids) — so switching back and
/// forth keeps both sets rather than overwriting one with the other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputBackendChoice {
    /// Pure Rust: XInput and Windows.Gaming.Input on Windows, evdev on
    /// Linux, IOKit on macOS, with the SDL controller database compiled in.
    /// The default because it needs no system library and maps every
    /// ordinary pad without asking the user anything.
    #[default]
    Gilrs,
    /// SDL2, loaded from the system at run time. Worth choosing for wheels,
    /// pedal sets, flight sticks and throttle quadrants: it reports a
    /// device's real control counts up front and reaches the condition and
    /// periodic force-feedback effects a wheel's motor needs, neither of
    /// which gilrs exposes.
    Sdl2,
}

impl InputBackendChoice {
    pub fn label(self) -> &'static str {
        match self {
            InputBackendChoice::Gilrs => "gilrs (recommended)",
            InputBackendChoice::Sdl2 => "SDL2",
        }
    }

    /// The wire value, matching this enum's serde spelling so the radio
    /// group's `value` attribute and the stored file agree without a second
    /// table to keep in step.
    pub fn value(self) -> &'static str {
        match self {
            InputBackendChoice::Gilrs => "gilrs",
            InputBackendChoice::Sdl2 => "sdl2",
        }
    }
}

// ---------------------------------------------------------------------------
// Screen labels for the emulator's vocabulary.
//
// Free functions rather than methods because the types are `emu_input`'s.
// That crate carries no user-facing prose on purpose — it has no idea what
// language a frontend speaks — so the words belong here.
// ---------------------------------------------------------------------------

/// Every RetroPad button, in the order the binding list presents them: the
/// d-pad, then the face diamond, then shoulders, triggers, stick clicks, and
/// finally start and select.
///
/// Grouped the way a player looks for them rather than in `emu_input`'s
/// [`RetroButton::ALL`] order, which follows libretro's numbering and
/// interleaves the two.
pub const BUTTON_ROWS: [RetroButton; 16] = [
    RetroButton::Up,
    RetroButton::Down,
    RetroButton::Left,
    RetroButton::Right,
    RetroButton::B,
    RetroButton::A,
    RetroButton::Y,
    RetroButton::X,
    RetroButton::L,
    RetroButton::R,
    RetroButton::L2,
    RetroButton::R2,
    RetroButton::L3,
    RetroButton::R3,
    RetroButton::Start,
    RetroButton::Select,
];

/// The RetroPad's four analog axis positions, in the order the screen shows
/// them.
pub const AXIS_ROWS: [AnalogAxis; 4] = [
    AnalogAxis::LeftX,
    AnalogAxis::LeftY,
    AnalogAxis::RightX,
    AnalogAxis::RightY,
];

/// What a button row is called on screen.
///
/// The physical position is spelled out for the face diamond because the
/// RetroPad is SNES-shaped: its `B` is the *bottom* face button and its `A`
/// the right-hand one, which is the opposite corner from an Xbox pad's B.
/// Nothing on this screen ever matches a physical letter to one of these —
/// a control is bound by pressing it.
pub fn button_label(button: RetroButton) -> &'static str {
    match button {
        RetroButton::Up => "D-pad up",
        RetroButton::Down => "D-pad down",
        RetroButton::Left => "D-pad left",
        RetroButton::Right => "D-pad right",
        RetroButton::B => "B (bottom face button)",
        RetroButton::A => "A (right face button)",
        RetroButton::Y => "Y (left face button)",
        RetroButton::X => "X (top face button)",
        RetroButton::L => "L (left shoulder)",
        RetroButton::R => "R (right shoulder)",
        RetroButton::L2 => "L2 (left trigger)",
        RetroButton::R2 => "R2 (right trigger)",
        RetroButton::L3 => "L3 (left stick click)",
        RetroButton::R3 => "R3 (right stick click)",
        RetroButton::Start => "Start",
        RetroButton::Select => "Select",
    }
}

/// A stable string for `key:` attributes and element ids.
pub fn button_slug(button: RetroButton) -> &'static str {
    match button {
        RetroButton::B => "b",
        RetroButton::Y => "y",
        RetroButton::Select => "select",
        RetroButton::Start => "start",
        RetroButton::Up => "up",
        RetroButton::Down => "down",
        RetroButton::Left => "left",
        RetroButton::Right => "right",
        RetroButton::A => "a",
        RetroButton::X => "x",
        RetroButton::L => "l",
        RetroButton::R => "r",
        RetroButton::L2 => "l2",
        RetroButton::R2 => "r2",
        RetroButton::L3 => "l3",
        RetroButton::R3 => "r3",
    }
}

pub fn axis_label(axis: AnalogAxis) -> &'static str {
    match axis {
        AnalogAxis::LeftX => "Left stick — horizontal",
        AnalogAxis::LeftY => "Left stick — vertical",
        AnalogAxis::RightX => "Right stick — horizontal",
        AnalogAxis::RightY => "Right stick — vertical",
    }
}

/// What a wheel or a flight stick usually drives through this axis, shown as
/// a hint so a player setting up hardware the RetroPad has no vocabulary for
/// can tell which row to use.
pub fn axis_hint(axis: AnalogAxis) -> &'static str {
    match axis {
        AnalogAxis::LeftX => "steering, or roll",
        AnalogAxis::LeftY => "pitch",
        AnalogAxis::RightX => "rudder, or a second stick",
        AnalogAxis::RightY => "throttle",
    }
}

pub fn axis_slug(axis: AnalogAxis) -> &'static str {
    match axis {
        AnalogAxis::LeftX => "left-x",
        AnalogAxis::LeftY => "left-y",
        AnalogAxis::RightX => "right-x",
        AnalogAxis::RightY => "right-y",
    }
}

pub fn half_label(half: AxisHalf) -> &'static str {
    match half {
        AxisHalf::Positive => "pushed one way",
        AxisHalf::Negative => "pushed the other way",
    }
}

pub fn hat_direction_label(direction: HatDirection) -> &'static str {
    match direction {
        HatDirection::Up => "up",
        HatDirection::Down => "down",
        HatDirection::Left => "left",
        HatDirection::Right => "right",
    }
}

/// The exponent a curve slider shows. [`Curve::Linear`] is exponent 1.0 —
/// the same curve — so one control drives both variants and the file still
/// stores the cheaper one when nothing has been shaped.
pub fn curve_exponent(curve: Curve) -> f32 {
    match curve {
        Curve::Linear => 1.0,
        Curve::Exponential { exponent } => exponent,
    }
}

/// Builds the variant that describes `exponent`, collapsing 1.0 back to
/// [`Curve::Linear`] so a player who drags a curve slider to the middle ends
/// with an unshaped axis rather than an exponential one that happens to be
/// flat.
pub fn curve_from_exponent(exponent: f32) -> Curve {
    if !exponent.is_finite() || (exponent - 1.0).abs() < 0.005 {
        Curve::Linear
    } else {
        Curve::Exponential { exponent }
    }
}

// ---------------------------------------------------------------------------
// Editing one device's rules.
//
// Free functions for the same reason the labels are: `DeviceBinding` is
// `emu_input`'s type. The emulator only ever reads a rule list, so none of
// this belongs there.
// ---------------------------------------------------------------------------

/// The RetroPad button a rule feeds, for finding the rule that owns a row.
///
/// [`Binding::HatDpad`] answers `None`: it feeds four rows at once and is
/// shown on its own line.
pub fn button_target(binding: &Binding) -> Option<RetroButton> {
    match binding {
        Binding::Button { button, .. } | Binding::AxisButton { button, .. } => Some(*button),
        Binding::Axis { .. } | Binding::HatDpad { .. } => None,
    }
}

pub fn axis_target(binding: &Binding) -> Option<AnalogAxis> {
    match binding {
        Binding::Axis { target, .. } => Some(*target),
        _ => None,
    }
}

/// Replaces every rule feeding `button`, then adds `binding`.
///
/// Replacement rather than accumulation: two rules on one RetroPad button
/// both fire, and the resulting "the button is stuck down" is untraceable
/// from a settings screen that shows only the rule added last.
pub fn set_button(device: &mut DeviceBinding, button: RetroButton, binding: Binding) {
    device
        .bindings
        .retain(|existing| button_target(existing) != Some(button));
    device.bindings.push(binding);
}

pub fn set_axis(device: &mut DeviceBinding, target: AnalogAxis, binding: Binding) {
    device
        .bindings
        .retain(|existing| axis_target(existing) != Some(target));
    device.bindings.push(binding);
}

pub fn clear_button(device: &mut DeviceBinding, button: RetroButton) {
    device
        .bindings
        .retain(|existing| button_target(existing) != Some(button));
}

pub fn clear_axis(device: &mut DeviceBinding, target: AnalogAxis) {
    device
        .bindings
        .retain(|existing| axis_target(existing) != Some(target));
}

pub fn rule_for_button(device: &DeviceBinding, button: RetroButton) -> Option<&Binding> {
    device
        .bindings
        .iter()
        .find(|existing| button_target(existing) == Some(button))
}

pub fn rule_for_axis(device: &DeviceBinding, target: AnalogAxis) -> Option<&Binding> {
    device
        .bindings
        .iter()
        .find(|existing| axis_target(existing) == Some(target))
}

/// Rewrites the transform of the rule driving `target`, if there is one.
///
/// Returns whether anything changed, so a caller does not persist a file it
/// did not alter.
pub fn tune_axis(device: &mut DeviceBinding, target: AnalogAxis, transform: AxisTransform) -> bool {
    for binding in &mut device.bindings {
        if let Binding::Axis {
            target: existing,
            transform: current,
            ..
        } = binding
        {
            if *existing == target {
                *current = transform;
                return true;
            }
        }
    }
    false
}

/// Rewrites the threshold of the axis-to-button rule feeding `button`.
pub fn set_threshold(device: &mut DeviceBinding, button: RetroButton, value: f32) -> bool {
    for binding in &mut device.bindings {
        if let Binding::AxisButton {
            button: existing,
            threshold,
            ..
        } = binding
        {
            if *existing == button {
                *threshold = value.clamp(0.05, 1.0);
                return true;
            }
        }
    }
    false
}

/// Whether a device entry says anything at all. An entry that does not is
/// worth removing: see [`ControllerConfig::forget`].
pub fn binding_is_empty(device: &DeviceBinding) -> bool {
    device.bindings.is_empty() && device.port.is_none()
}

// ---------------------------------------------------------------------------
// Force feedback and per-device extras.
// ---------------------------------------------------------------------------

/// Which force-feedback effects a device is allowed to run, and how hard.
///
/// Stored per device rather than globally because the answer is a property
/// of the hardware and the player's tolerance for it, not of the game: a
/// direct-drive wheel at full strength and a belt wheel at full strength are
/// different amounts of force.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ForceFeedbackSettings {
    /// Master switch. Off means the device is never sent an effect at all,
    /// which is not the same as a strength of zero — a zero-strength
    /// condition effect still fights the wheel's own centring spring.
    pub enabled: bool,
    /// Overall scale, 0.0..=1.0, applied to every effect this device runs.
    /// This is the rumble strength for a pad; a pad has nothing else.
    pub strength: f32,
    /// Constant force: the sustained pull of grip loading up in a corner.
    pub constant: bool,
    /// Periodic waveforms: kerbs, rumble strips, engine vibration.
    pub periodic: bool,
    /// Spring: force proportional to how far the wheel is from centre.
    pub spring: bool,
    /// Damper: force proportional to how fast it is being turned.
    pub damper: bool,
    /// Friction: a constant resistance to movement.
    pub friction: bool,
    /// Inertia: resistance proportional to acceleration. The rarest of the
    /// four conditions in real hardware.
    pub inertia: bool,
    /// Self-centring strength, 0.0..=1.0. `None` means "leave the driver's
    /// own autocentre alone"; `Some(0.0)` means "turn it off", which is what
    /// a wheel running a spring effect from the game needs, because the two
    /// springs otherwise fight each other.
    pub autocentre: Option<f32>,
}

impl Default for ForceFeedbackSettings {
    /// Everything the hardware can do, at full strength, with the driver's
    /// autocentre left as the driver set it. A player who plugs in a wheel
    /// and starts a game should feel the game.
    fn default() -> Self {
        Self {
            enabled: true,
            strength: 1.0,
            constant: true,
            periodic: true,
            spring: true,
            damper: true,
            friction: true,
            inertia: true,
            autocentre: None,
        }
    }
}

/// A DualSense trigger's resistance profile, as this install stores it.
///
/// The numbers are the hardware's own units, not percentages: positions run
/// 0..=9 across the trigger's travel and strengths 0..=8, because that is the
/// resolution the pad's firmware accepts. A slider showing 0..=100 would
/// quantise invisibly and two different settings would feel identical.
///
/// Mirrors `emu_input_hid::dualsense::TriggerEffect`, which carries no serde
/// derive and so cannot be stored directly. [`TriggerEffect::to_hid`] is the
/// one-way conversion, and `every_preset_is_one_the_pad_accepts` puts each
/// preset through that crate's own validator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TriggerEffect {
    /// No resistance; the trigger moves freely.
    #[default]
    Off,
    /// Constant resistance from `start` to the end of travel — a bowstring,
    /// a stiff brake pedal.
    Feedback { start: u8, strength: u8 },
    /// Resistance that builds from `start` and releases at `end`: the
    /// trigger gives way, like a firearm.
    Weapon { start: u8, end: u8, strength: u8 },
    /// The actuator pulses against the finger from `start` onward — an
    /// engine, a drill.
    Vibration {
        start: u8,
        strength: u8,
        frequency: u8,
    },
}

impl TriggerEffect {
    /// The four modes, as the picker offers them, each with settings that
    /// are plainly different from a free trigger rather than a nominal
    /// minimum nobody can feel.
    pub fn presets() -> [TriggerEffect; 4] {
        [
            TriggerEffect::Off,
            TriggerEffect::Feedback {
                start: 3,
                strength: 6,
            },
            TriggerEffect::Weapon {
                start: 3,
                end: 7,
                strength: 7,
            },
            TriggerEffect::Vibration {
                start: 2,
                strength: 6,
                frequency: 20,
            },
        ]
    }

    pub fn mode(self) -> &'static str {
        match self {
            TriggerEffect::Off => "off",
            TriggerEffect::Feedback { .. } => "feedback",
            TriggerEffect::Weapon { .. } => "weapon",
            TriggerEffect::Vibration { .. } => "vibration",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TriggerEffect::Off => "Free — no resistance",
            TriggerEffect::Feedback { .. } => "Resistance — firm all the way",
            TriggerEffect::Weapon { .. } => "Weapon — resists, then gives way",
            TriggerEffect::Vibration { .. } => "Vibration — pulses under the finger",
        }
    }

    /// The strength field every variant except [`TriggerEffect::Off`] has.
    pub fn strength(self) -> Option<u8> {
        match self {
            TriggerEffect::Off => None,
            TriggerEffect::Feedback { strength, .. }
            | TriggerEffect::Weapon { strength, .. }
            | TriggerEffect::Vibration { strength, .. } => Some(strength),
        }
    }

    /// Returns this effect with its strength replaced, clamped to the
    /// hardware's 0..=8. A strength of zero is folded to
    /// [`TriggerEffect::Off`], matching what the pad does with it, so the
    /// screen never shows an active effect exerting nothing.
    pub fn with_strength(self, strength: u8) -> Self {
        let strength = strength.min(8);
        if strength == 0 {
            return TriggerEffect::Off;
        }
        match self {
            TriggerEffect::Off => TriggerEffect::Off,
            TriggerEffect::Feedback { start, .. } => TriggerEffect::Feedback { start, strength },
            TriggerEffect::Weapon { start, end, .. } => TriggerEffect::Weapon {
                start,
                end,
                strength,
            },
            TriggerEffect::Vibration {
                start, frequency, ..
            } => TriggerEffect::Vibration {
                start,
                strength,
                frequency,
            },
        }
    }

    /// The effect as the pad's own crate spells it, for whoever holds the
    /// HID handle when a game starts.
    pub fn to_hid(self) -> emu_input_hid::dualsense::TriggerEffect {
        use emu_input_hid::dualsense::TriggerEffect as Hid;
        match self {
            TriggerEffect::Off => Hid::Off,
            TriggerEffect::Feedback { start, strength } => Hid::Feedback { start, strength },
            TriggerEffect::Weapon {
                start,
                end,
                strength,
            } => Hid::Weapon {
                start,
                end,
                strength,
            },
            TriggerEffect::Vibration {
                start,
                strength,
                frequency,
            } => Hid::Vibration {
                start,
                strength,
                frequency,
            },
        }
    }
}

/// A colour for a pad's light bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    /// Parses the `#rrggbb` an `<input type="color">` produces. Anything
    /// else answers `None` rather than a silently wrong colour.
    pub fn parse_hex(text: &str) -> Option<Rgb> {
        let hex = text.strip_prefix('#').unwrap_or(text);
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Rgb {
            r: u8::from_str_radix(&hex[0..2], 16).ok()?,
            g: u8::from_str_radix(&hex[2..4], 16).ok()?,
            b: u8::from_str_radix(&hex[4..6], 16).ok()?,
        })
    }

    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// The colour the console assigns to a player port, so a pad that has
    /// just been told to show a colour starts at the one its owner expects
    /// rather than at an arbitrary blue.
    ///
    /// Taken from `emu_input_hid`, which owns the table.
    pub fn for_player(port: u32) -> Self {
        Self::from_hid(emu_input_hid::Rgb::for_player(port))
    }

    pub fn from_hid(colour: emu_input_hid::Rgb) -> Self {
        Self {
            r: colour.r,
            g: colour.g,
            b: colour.b,
        }
    }
}

/// The extras a raw-HID connection reaches on one pad.
///
/// Every field is only ever *shown* when the device probe says that model
/// has the hardware — see `crate::input_devices::Extras`, which is
/// `emu_input_hid`'s own probe. Stored for every device that has any of
/// them, and applied when a game starts, because setting a light bar needs
/// the HID handle the emulator opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HidExtraSettings {
    /// `None` leaves the pad's own colour alone.
    pub lightbar: Option<Rgb>,
    /// Whether the numbered player LEDs show this pad's port.
    pub player_indicator: bool,
    /// The microphone-mute LED, on pads that have one.
    pub mic_led: bool,
    pub trigger_left: TriggerEffect,
    pub trigger_right: TriggerEffect,
}

// ---------------------------------------------------------------------------
// The file.
// ---------------------------------------------------------------------------

/// Everything this install has decided about controllers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControllerConfig {
    pub backend: InputBackendChoice,
    /// Whether the emulator additionally opens pads over raw HID for the
    /// extras their platform driver hides. An enhancement layered on top of
    /// whichever backend is selected — the pad is still read through that
    /// backend — and off by default because opening a HID handle to a pad
    /// another program is already holding is not universally safe.
    pub raw_hid: bool,
    /// The emulator's own [`BindingConfig`], stored verbatim.
    ///
    /// This screen edits the `global` layer only — a per-game override
    /// belongs on the game, where the player can see which game they are
    /// overriding — but the `games` map is carried through untouched, since
    /// dropping it on save would delete overrides made elsewhere.
    pub bindings: BindingConfig,
    pub force_feedback: BTreeMap<DeviceKey, ForceFeedbackSettings>,
    pub extras: BTreeMap<DeviceKey, HidExtraSettings>,
}

impl ControllerConfig {
    /// The global-layer bindings for one device, creating an empty entry if
    /// this is the first rule being recorded for it.
    pub fn device_mut(&mut self, key: &DeviceKey) -> &mut DeviceBinding {
        self.bindings
            .global
            .devices
            .entry(key.clone())
            .or_insert_with(|| DeviceBinding::new(Vec::new()))
    }

    pub fn device(&self, key: &DeviceKey) -> Option<&DeviceBinding> {
        self.bindings.global.devices.get(key)
    }

    /// This device's force-feedback settings, or the defaults if it has
    /// never been touched. Returned by value: an untouched device has no
    /// entry in the file, and creating one just to read it would fill the
    /// file with every pad ever plugged in.
    pub fn force_feedback_for(&self, key: &DeviceKey) -> ForceFeedbackSettings {
        self.force_feedback.get(key).copied().unwrap_or_default()
    }

    pub fn extras_for(&self, key: &DeviceKey) -> HidExtraSettings {
        self.extras.get(key).copied().unwrap_or_default()
    }

    /// Drops a device's entries entirely, which is what "reset this
    /// controller" means: with no entry at all, a gamepad falls back to the
    /// automatic mapping `emu_input` derives from its layout, and that is a
    /// state a stored-but-empty entry could not express.
    pub fn forget(&mut self, key: &DeviceKey) {
        self.bindings.global.devices.remove(key);
        self.force_feedback.remove(key);
        self.extras.remove(key);
    }
}

/// `%APPDATA%\StreamIt\controllers.json` on Windows, `~/.config/streamit/
/// controllers.json` on Linux, `~/Library/Application Support/StreamIt/…`
/// on macOS — the same per-user directory `client_prefs` and `server_config`
/// already write to.
pub fn storage_path() -> Option<PathBuf> {
    let mut dir = dirs::config_dir()?;
    dir.push("StreamIt");
    Some(dir.join("controllers.json"))
}

/// Reads the stored configuration.
///
/// A missing file is the normal first-run case. A *corrupt* one is
/// deliberately also not an error the caller handles: this screen exists to
/// rebuild the configuration, and refusing to open it because the file it
/// edits is unreadable would leave the user with no way to fix anything.
pub fn load() -> ControllerConfig {
    storage_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Persists `config`, returning the OS error as a string on failure.
///
/// Reported rather than swallowed: a binding that did not save looks
/// identical to one that did until the next launch, by which time the player
/// has forgotten what they changed.
pub fn save(config: &ControllerConfig) -> Result<(), String> {
    let path = storage_path()
        .ok_or_else(|| "couldn't resolve a per-user config directory on this system".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let text = serde_json::to_string_pretty(config).map_err(|err| err.to_string())?;
    std::fs::write(path, text).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> DeviceKey {
        DeviceKey(text.to_string())
    }

    fn empty() -> DeviceBinding {
        DeviceBinding::new(Vec::new())
    }

    #[test]
    fn a_curve_slider_back_at_the_middle_stores_a_linear_axis() {
        assert_eq!(curve_from_exponent(1.0), Curve::Linear);
        assert_eq!(curve_from_exponent(1.002), Curve::Linear);
        assert_eq!(
            curve_from_exponent(2.0),
            Curve::Exponential { exponent: 2.0 }
        );
        assert_eq!(curve_exponent(Curve::Linear), 1.0);
        assert_eq!(curve_exponent(Curve::Exponential { exponent: 1.5 }), 1.5);
    }

    #[test]
    fn binding_a_button_replaces_the_rule_that_fed_it() {
        let mut device = empty();
        set_button(
            &mut device,
            RetroButton::A,
            Binding::Button {
                source: Digital::Button(4),
                button: RetroButton::A,
            },
        );
        set_button(
            &mut device,
            RetroButton::A,
            Binding::Button {
                source: Digital::Button(9),
                button: RetroButton::A,
            },
        );
        assert_eq!(device.bindings.len(), 1);
        assert_eq!(
            rule_for_button(&device, RetroButton::A),
            Some(&Binding::Button {
                source: Digital::Button(9),
                button: RetroButton::A,
            })
        );
    }

    #[test]
    fn an_axis_half_can_press_a_button_without_disturbing_the_axis_rules() {
        let mut device = empty();
        set_axis(
            &mut device,
            AnalogAxis::LeftX,
            Binding::Axis {
                axis: 0,
                target: AnalogAxis::LeftX,
                transform: AxisTransform::direct(),
            },
        );
        set_button(
            &mut device,
            RetroButton::R2,
            Binding::AxisButton {
                axis: 2,
                half: AxisHalf::Positive,
                threshold: 0.5,
                button: RetroButton::R2,
            },
        );
        assert_eq!(device.bindings.len(), 2);
        assert!(rule_for_axis(&device, AnalogAxis::LeftX).is_some());
        assert!(set_threshold(&mut device, RetroButton::R2, 0.8));
        assert!(matches!(
            rule_for_button(&device, RetroButton::R2),
            Some(Binding::AxisButton { threshold, .. }) if (*threshold - 0.8).abs() < 1e-6
        ));
    }

    #[test]
    fn tuning_an_axis_only_touches_the_rule_that_drives_it() {
        let mut device = empty();
        set_axis(
            &mut device,
            AnalogAxis::LeftX,
            Binding::Axis {
                axis: 0,
                target: AnalogAxis::LeftX,
                transform: AxisTransform::direct(),
            },
        );
        set_axis(
            &mut device,
            AnalogAxis::RightY,
            Binding::Axis {
                axis: 3,
                target: AnalogAxis::RightY,
                transform: AxisTransform::direct(),
            },
        );
        let tuned = AxisTransform {
            deadzone: 0.4,
            invert: true,
            ..AxisTransform::direct()
        };
        assert!(tune_axis(&mut device, AnalogAxis::RightY, tuned));
        assert!(matches!(
            rule_for_axis(&device, AnalogAxis::RightY),
            Some(Binding::Axis { transform, .. }) if transform.invert && transform.deadzone == 0.4
        ));
        assert!(matches!(
            rule_for_axis(&device, AnalogAxis::LeftX),
            Some(Binding::Axis { transform, .. }) if !transform.invert
        ));
    }

    #[test]
    fn tuning_an_unbound_axis_reports_that_it_changed_nothing() {
        let mut device = empty();
        assert!(!tune_axis(&mut device, AnalogAxis::LeftX, AxisTransform::stick()));
        assert!(!set_threshold(&mut device, RetroButton::A, 0.5));
        assert!(binding_is_empty(&device));
    }

    #[test]
    fn clearing_a_row_leaves_every_other_rule_alone() {
        let mut device = empty();
        set_button(
            &mut device,
            RetroButton::A,
            Binding::Button {
                source: Digital::Button(1),
                button: RetroButton::A,
            },
        );
        set_axis(
            &mut device,
            AnalogAxis::LeftX,
            Binding::Axis {
                axis: 0,
                target: AnalogAxis::LeftX,
                transform: AxisTransform::direct(),
            },
        );
        clear_button(&mut device, RetroButton::A);
        assert!(rule_for_button(&device, RetroButton::A).is_none());
        assert!(rule_for_axis(&device, AnalogAxis::LeftX).is_some());
        clear_axis(&mut device, AnalogAxis::LeftX);
        assert!(device.bindings.is_empty());
    }

    /// The emulator reads this file with `emu_input`'s own types. They are
    /// re-exported rather than copied, so the only thing left to pin is that
    /// `ControllerConfig` nests them where the emulator looks — and that a
    /// hand-written file in the documented shape still parses.
    #[test]
    fn the_stored_shape_is_the_one_the_emulator_reads() {
        let mut config = ControllerConfig::default();
        let device = config.device_mut(&key("usb:046d:c29b"));
        device.port = Some(0);
        device.bindings = vec![
            Binding::Button {
                source: Digital::Button(3),
                button: RetroButton::L2,
            },
            Binding::Button {
                source: Digital::Hat {
                    hat: 0,
                    direction: HatDirection::Up,
                },
                button: RetroButton::Up,
            },
            Binding::Axis {
                axis: 0,
                target: AnalogAxis::LeftX,
                transform: AxisTransform::direct(),
            },
            Binding::AxisButton {
                axis: 2,
                half: AxisHalf::Negative,
                threshold: 0.5,
                button: RetroButton::R2,
            },
            Binding::HatDpad { hat: 0 },
        ];

        let json = serde_json::to_value(&config).expect("serialises");
        let rules = &json["bindings"]["global"]["devices"]["usb:046d:c29b"]["bindings"];
        assert_eq!(rules[0]["button"]["source"]["button"], 3);
        assert_eq!(rules[0]["button"]["button"], "l2");
        assert_eq!(rules[1]["button"]["source"]["hat"]["direction"], "up");
        assert_eq!(rules[2]["axis"]["target"], "left-x");
        assert_eq!(rules[2]["axis"]["transform"]["curve"], "linear");
        assert_eq!(rules[3]["axis-button"]["half"], "negative");
        assert_eq!(rules[4]["hat-dpad"]["hat"], 0);

        let round_tripped: BindingConfig =
            serde_json::from_value(json["bindings"].clone()).expect("emu_input parses it back");
        assert_eq!(round_tripped, config.bindings);
    }

    #[test]
    fn per_game_overrides_written_elsewhere_survive_a_save_from_this_screen() {
        let stored = r#"{
            "backend": "sdl2",
            "bindings": {
                "games": {
                    "sha256:abc": { "devices": { "id:deadbeef": { "bindings": [] } } }
                }
            }
        }"#;
        let mut config: ControllerConfig = serde_json::from_str(stored).expect("parses");
        assert_eq!(config.backend, InputBackendChoice::Sdl2);
        set_button(
            config.device_mut(&key("id:deadbeef")),
            RetroButton::A,
            Binding::Button {
                source: Digital::Button(1),
                button: RetroButton::A,
            },
        );
        let round_tripped: ControllerConfig =
            serde_json::from_str(&serde_json::to_string(&config).expect("serialises"))
                .expect("parses");
        assert!(round_tripped.bindings.games.contains_key("sha256:abc"));
        assert!(round_tripped.device(&key("id:deadbeef")).is_some());
    }

    #[test]
    fn a_file_from_an_older_build_still_loads() {
        let config: ControllerConfig = serde_json::from_str("{}").expect("parses");
        assert_eq!(config.backend, InputBackendChoice::Gilrs);
        assert!(!config.raw_hid);
        assert!(config.bindings.global.devices.is_empty());
    }

    #[test]
    fn an_untouched_device_reads_its_defaults_without_gaining_an_entry() {
        let config = ControllerConfig::default();
        let feedback = config.force_feedback_for(&key("usb:054c:0ce6"));
        assert!(feedback.enabled);
        assert_eq!(feedback.strength, 1.0);
        assert_eq!(feedback.autocentre, None);
        assert_eq!(
            config.extras_for(&key("usb:054c:0ce6")),
            HidExtraSettings::default()
        );
        assert!(config.force_feedback.is_empty());
    }

    #[test]
    fn forgetting_a_device_removes_every_trace_of_it() {
        let mut config = ControllerConfig::default();
        config.device_mut(&key("usb:054c:0ce6")).port = Some(1);
        config
            .force_feedback
            .insert(key("usb:054c:0ce6"), ForceFeedbackSettings::default());
        config
            .extras
            .insert(key("usb:054c:0ce6"), HidExtraSettings::default());
        config.forget(&key("usb:054c:0ce6"));
        assert!(config.bindings.global.devices.is_empty());
        assert!(config.force_feedback.is_empty());
        assert!(config.extras.is_empty());
    }

    #[test]
    fn a_trigger_strength_of_zero_is_a_free_trigger() {
        let weapon = TriggerEffect::Weapon {
            start: 3,
            end: 7,
            strength: 7,
        };
        assert_eq!(weapon.with_strength(0), TriggerEffect::Off);
        assert_eq!(
            weapon.with_strength(200),
            TriggerEffect::Weapon {
                start: 3,
                end: 7,
                strength: 8
            }
        );
        assert_eq!(TriggerEffect::Off.with_strength(5), TriggerEffect::Off);
    }

    /// The picker must not offer a setting the pad rejects. `emu_input_hid`
    /// validates every parameter against the zones and steps the firmware
    /// has, so its own validator is the only authority worth asserting
    /// against — a table copied into this file could drift from it.
    #[test]
    fn every_preset_is_one_the_pad_accepts() {
        for preset in TriggerEffect::presets() {
            preset
                .to_hid()
                .validate()
                .unwrap_or_else(|err| panic!("{preset:?} is not a valid trigger effect: {err}"));
            // And so is every strength the slider under it can reach.
            for strength in 0..=8u8 {
                let adjusted = preset.with_strength(strength);
                adjusted.to_hid().validate().unwrap_or_else(|err| {
                    panic!("{adjusted:?} is not a valid trigger effect: {err}")
                });
            }
        }
    }

    #[test]
    fn a_stored_trigger_effect_reaches_the_pad_unchanged() {
        use emu_input_hid::dualsense::TriggerEffect as Hid;
        assert_eq!(TriggerEffect::Off.to_hid(), Hid::Off);
        assert_eq!(
            TriggerEffect::Weapon {
                start: 3,
                end: 7,
                strength: 7
            }
            .to_hid(),
            Hid::Weapon {
                start: 3,
                end: 7,
                strength: 7
            }
        );
        assert_eq!(
            TriggerEffect::Vibration {
                start: 2,
                strength: 6,
                frequency: 20
            }
            .to_hid(),
            Hid::Vibration {
                start: 2,
                strength: 6,
                frequency: 20
            }
        );
    }

    #[test]
    fn a_colour_round_trips_through_the_form_control_spelling() {
        let colour = Rgb {
            r: 0x1e,
            g: 0xa0,
            b: 0xff,
        };
        assert_eq!(colour.to_hex(), "#1ea0ff");
        assert_eq!(Rgb::parse_hex("#1ea0ff"), Some(colour));
        assert_eq!(Rgb::parse_hex("1ea0ff"), Some(colour));
        assert_eq!(Rgb::parse_hex("#12345"), None);
        assert_eq!(Rgb::parse_hex("#zzzzzz"), None);
    }

    /// The starting colour comes from the pad's own console convention, not
    /// from a literal here, so the four ports stay distinguishable.
    #[test]
    fn each_player_port_starts_on_its_own_colour() {
        let colours: Vec<Rgb> = (0..4).map(Rgb::for_player).collect();
        let mut distinct = colours.clone();
        distinct.dedup();
        assert_eq!(distinct.len(), colours.len());
        assert_eq!(Rgb::from_hid(emu_input_hid::Rgb::new(1, 2, 3)), Rgb { r: 1, g: 2, b: 3 });
    }

    #[test]
    fn the_backend_radio_value_and_the_stored_value_are_the_same_string() {
        for choice in [InputBackendChoice::Gilrs, InputBackendChoice::Sdl2] {
            let stored = serde_json::to_value(choice).expect("serialises");
            assert_eq!(stored.as_str(), Some(choice.value()));
            // And back, so the radio group's own `value` attribute is a
            // string the file can be written with.
            let parsed: InputBackendChoice =
                serde_json::from_value(stored).expect("deserialises");
            assert_eq!(parsed, choice);
        }
    }

    /// Every row the screen draws needs a label and a slug, and the slugs
    /// key DOM elements, so a duplicate would make two rows share an id.
    #[test]
    fn every_row_has_a_distinct_slug() {
        let mut slugs: Vec<&str> = BUTTON_ROWS.iter().map(|b| button_slug(*b)).collect();
        slugs.extend(AXIS_ROWS.iter().map(|a| axis_slug(*a)));
        let count = slugs.len();
        slugs.sort_unstable();
        slugs.dedup();
        assert_eq!(slugs.len(), count);
    }

    /// The rows are the screen's own ordering of `emu_input`'s buttons; a
    /// button added there and not here would silently become unbindable.
    #[test]
    fn the_button_rows_cover_every_retropad_button() {
        let mut rows = BUTTON_ROWS;
        let mut all = RetroButton::ALL;
        rows.sort_unstable();
        all.sort_unstable();
        assert_eq!(rows, all);
    }
}
