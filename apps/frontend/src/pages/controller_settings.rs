//! `/settings/controllers` — which input backend the emulator uses, what
//! every control on a wheel or a flight stick does, how much force feedback
//! each device gets, and the per-device extras a raw-HID connection reaches.
//!
//! Desktop-only, like the playback settings beside it: emulation runs in the
//! desktop app, so there is no controller for a browser tab to configure.
//!
//! # The distinction the whole page is built around
//!
//! A **gamepad** is playable the moment it is plugged in — the emulator
//! derives its mapping from the pad's physical layout and seats it on a
//! player port itself — so the row says "ready" and offers nothing to set
//! up. A **generic device** — a wheel, a HOTAS, a pedal set, a button box —
//! has arbitrary controls and no convention about which is which, so nothing
//! guesses at it and it stays off every player port until somebody says what
//! its controls do. The two are told apart by `emu_input`'s own
//! `DeviceClass`, reported by the backend, not decided here: the same answer
//! has to hold when the emulator reads the device later.
//!
//! # Nothing is offered that the hardware cannot do
//!
//! Every control on this page is gated on a real answer about the connected
//! device: force feedback appears only for a device reporting a motor, the
//! condition-effect toggles only for one reporting condition effects, and
//! the per-device extras only where `emu_input_hid`'s probe says that model
//! has the hardware *and* a profile there drives it. A device that says "not
//! known yet" — a wireless adaptor with no pad paired to it — is made to say
//! so rather than drawn as though the features were absent.
//!
//! # What happens live, and what is written down
//!
//! Enumeration, the press-to-bind capture, the axis preview bars and the
//! rumble test all run against the controller in your hands right now. The
//! rest is configuration: it is written to `controllers.json` in the
//! emulator's own format and applied when a game starts, because setting a
//! light bar or uploading a spring effect needs the handle the emulator
//! opens.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use dioxus::prelude::*;

use crate::controller_config::{
    self, AnalogAxis, AxisTransform, Binding, ControllerConfig, DeviceBinding, DeviceKey, Digital,
    ForceFeedbackSettings, HidExtraSettings, InputBackendChoice, RetroButton, Rgb, TriggerEffect,
    AXIS_ROWS, BUTTON_ROWS,
};
use crate::input_devices::{self, DeviceSnapshot, Extras, HapticSupport, InputDevices, MAX_PLAYERS};

/// How often the device list, the axis previews and the binding capture are
/// refreshed.
///
/// Fast enough that a wheel's preview bar tracks the wheel, slow enough that
/// a settings screen left open is not a busy loop. Nothing here is driving a
/// game.
const POLL_INTERVAL: Duration = Duration::from_millis(40);

/// One thing on the RetroPad a rule can feed — the row a capture is being
/// recorded for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Button(RetroButton),
    Axis(AnalogAxis),
}

impl Target {
    fn slug(self) -> &'static str {
        match self {
            Target::Button(button) => controller_config::button_slug(button),
            Target::Axis(axis) => controller_config::axis_slug(axis),
        }
    }
}

/// A binding capture in progress: which device is being listened to, and
/// which RetroPad input the next control actuated will drive.
#[derive(Clone, Debug, PartialEq)]
struct Listening {
    key: DeviceKey,
    target: Target,
}

#[component]
pub fn ControllerSettingsPage() -> Element {
    let config = use_signal(controller_config::load);
    let save_error = use_signal(|| None::<String>);
    let mut devices = use_signal(Vec::<DeviceSnapshot>::new);
    let mut expanded = use_signal(|| None::<DeviceKey>);
    let mut listening = use_signal(|| None::<Listening>);
    let mut capture_hint = use_signal(|| None::<String>);
    let mut axis_values = use_signal(BTreeMap::<u32, f32>::new);
    let mut backend_error = use_signal(|| None::<String>);

    // Opened once, for as long as this page is on screen. A media
    // application should not hold a handle on every pad in the system while
    // it is playing a film, and the backend is dropped with the page.
    let (source, open_error) = use_hook(|| match InputDevices::open() {
        Ok(input) => (Rc::new(RefCell::new(Some(input))), None),
        Err(error) => (Rc::new(RefCell::new(None)), Some(error)),
    });

    use_hook({
        let source = source.clone();
        move || {
            // The backend does not announce devices that were connected
            // before it started, so the initial list is read directly; after
            // this the event stream is the only source.
            if let Some(input) = source.borrow().as_ref() {
                devices.set(input.devices());
            }

            spawn(async move {
                loop {
                    tokio::time::sleep(POLL_INTERVAL).await;

                    // The borrow is released before any signal is written: a
                    // write can schedule a render, and a render reads the
                    // same source through the event handlers below.
                    let (poll, refreshed, values) = {
                        let mut guard = source.borrow_mut();
                        let Some(input) = guard.as_mut() else {
                            return;
                        };
                        let poll = input.poll();
                        let refreshed = poll.devices_changed.then(|| input.devices());
                        let values = expanded
                            .peek()
                            .as_ref()
                            .map(|key| input.axis_values(key))
                            .unwrap_or_default();
                        (poll, refreshed, values)
                    };

                    if *backend_error.peek() != poll.error {
                        backend_error.set(poll.error.clone());
                    }

                    if let Some(refreshed) = refreshed {
                        // A device that has gone is not a device to keep a
                        // binding panel open on. Read out of the signal
                        // before the branch rather than inside its condition:
                        // a `peek` guard would still be borrowed when the
                        // body writes the same signal.
                        let open = expanded.peek().clone();
                        if let Some(key) = open {
                            if !refreshed.iter().any(|device| device.key == key) {
                                expanded.set(None);
                                listening.set(None);
                            }
                        }
                        devices.set(refreshed);
                    }

                    // Written only when it changed, so a page nobody is
                    // touching does not re-render forty times a second.
                    if *axis_values.peek() != values {
                        axis_values.set(values);
                    }

                    let Some((key, control)) = poll.captured else {
                        continue;
                    };
                    let Some(target) = listening.peek().clone().filter(|t| t.key == key) else {
                        continue;
                    };

                    match rule_for(target.target, control) {
                        Some(binding) => {
                            let mut next = config.peek().clone();
                            let device = next.device_mut(&key);
                            match target.target {
                                Target::Button(button) => {
                                    controller_config::set_button(device, button, binding)
                                }
                                Target::Axis(axis) => {
                                    controller_config::set_axis(device, axis, binding)
                                }
                            }
                            persist(config, save_error, next);
                            listening.set(None);
                            capture_hint.set(None);
                        }
                        // Still listening: the player actuated something
                        // that cannot drive this row, and saying so is more
                        // use than ignoring it. The capture consumed itself
                        // on that control, so it is re-armed here or the row
                        // would sit waiting for an event it never gets.
                        None => {
                            if let Some(input) = source.borrow_mut().as_mut() {
                                input.listen(&key);
                            }
                            capture_hint.set(Some(
                                "That's a button — it's either pressed or it isn't. Move the \
                                 axis you want on this stick or pedal instead."
                                    .to_string(),
                            ));
                        }
                    }
                }
            });
        }
    });

    let selected_backend = config.read().backend;
    let raw_hid = config.read().raw_hid;
    let device_list = devices.read().clone();
    let listening_now = listening.read().clone();
    let hint = capture_hint.read().clone();
    let values = axis_values.read().clone();
    let backend_message = backend_error.read().clone();
    let open_key = expanded.read().clone();

    let ready_count = device_list
        .iter()
        .filter(|device| device.is_ready_out_of_the_box())
        .count();
    let needs_setup = device_list.len() - ready_count;

    rsx! {
        div { class: "page page-controller-settings cs-page",
            header { class: "cs-page-header",
                h1 { "Controllers" }
                p { class: "cs-page-subtitle",
                    "Ordinary gamepads are mapped for you the moment they're plugged in. \
                     Wheels, flight sticks and pedal sets have no standard layout, so this \
                     is where you tell StreamIt what their controls do."
                }
            }

            if let Some(message) = save_error.read().as_ref() {
                div { class: "form-error cs-save-error", role: "alert",
                    "Couldn't save your controller settings: {message}"
                }
            }

            section { class: "cs-card",
                h2 { "Input backend" }
                p { class: "cs-pref-hint",
                    "Which library reads your controllers while a game is running. Both see \
                     the same hardware; they differ in how much of it they can describe."
                }
                div { class: "ct-backend-choices", role: "radiogroup",
                    "aria-label": "Input backend",
                    BackendOption {
                        choice: InputBackendChoice::Gilrs,
                        selected: selected_backend == InputBackendChoice::Gilrs,
                        description: "Pure Rust, nothing to install. Maps every ordinary \
                                      gamepad on sight and drives its rumble motors."
                            .to_string(),
                        on_pick: move |choice: InputBackendChoice| {
                            let mut next = config.peek().clone();
                            next.backend = choice;
                            persist(config, save_error, next);
                        },
                    }
                    BackendOption {
                        choice: InputBackendChoice::Sdl2,
                        selected: selected_backend == InputBackendChoice::Sdl2,
                        description: "Needs SDL2 installed on this machine. Worth it for \
                                      wheels and flight hardware: it reports a device's real \
                                      control counts up front, and it reaches the spring, \
                                      damper, friction and inertia effects a wheel's motor \
                                      renders."
                            .to_string(),
                        on_pick: move |choice: InputBackendChoice| {
                            let mut next = config.peek().clone();
                            next.backend = choice;
                            persist(config, save_error, next);
                        },
                    }
                }

                if selected_backend != input_devices::BUILT_IN_BACKEND {
                    p { class: "cs-inherit-warning", role: "status",
                        "Games will use SDL2. The list below is this app's own view of your \
                         hardware, which is read through gilrs — the two number a device's \
                         controls differently, so bindings you record here describe the \
                         gilrs numbering. Bind a wheel with the backend you'll play with."
                    }
                }

                div { class: "ct-hid",
                    label { class: "ct-hid-label",
                        input {
                            r#type: "checkbox",
                            checked: raw_hid,
                            onchange: move |evt| {
                                let mut next = config.peek().clone();
                                next.raw_hid = evt.checked();
                                persist(config, save_error, next);
                            },
                        }
                        span { class: "ct-hid-title", "Raw HID access for supported pads" }
                        span { class: "cs-source-badge", "Advanced" }
                    }
                    p { class: "cs-pref-hint",
                        "Not a third backend: your pads are still read through the backend \
                         above. This adds a second, direct connection to the handful of pads \
                         whose extras the platform driver hides — a DualSense's adaptive \
                         triggers and light bar, a DualShock 4's light bar. It applies per \
                         device, only to models StreamIt has a profile for, and it is off by \
                         default because another program already holding the pad can refuse \
                         to share it."
                    }
                }
            }

            section { class: "cs-card",
                div { class: "cs-card-heading",
                    h2 { "Connected controllers" }
                    if !device_list.is_empty() {
                        span { class: "cs-muted",
                            if needs_setup == 0 {
                                "All set — nothing needs configuring"
                            } else {
                                "{needs_setup} of {device_list.len()} need binding"
                            }
                        }
                    }
                }

                if let Some(error) = open_error.as_ref() {
                    p { class: "form-error", role: "alert",
                        "Couldn't read this machine's controllers: {error}"
                    }
                } else if let Some(error) = backend_message.as_ref() {
                    p { class: "form-error", role: "alert",
                        "The controller backend stopped responding: {error}"
                    }
                } else if device_list.is_empty() {
                    p { class: "cs-muted",
                        "Nothing plugged in. Connect a controller and it will appear here."
                    }
                }

                for device in device_list.iter() {
                    DeviceCard {
                        key: "{device.key}",
                        snapshot: device.clone(),
                        binding: config
                            .read()
                            .device(&device.key)
                            .cloned()
                            .unwrap_or_else(|| DeviceBinding::new(Vec::new())),
                        feedback: config.read().force_feedback_for(&device.key),
                        extras: config.read().extras_for(&device.key),
                        raw_hid,
                        emulator_backend: selected_backend,
                        expanded: open_key.as_ref() == Some(&device.key),
                        listening: listening_now
                            .as_ref()
                            .filter(|target| target.key == device.key)
                            .map(|target| target.target),
                        hint: listening_now
                            .as_ref()
                            .filter(|target| target.key == device.key)
                            .and(hint.clone()),
                        axis_values: if open_key.as_ref() == Some(&device.key) {
                            values.clone()
                        } else {
                            BTreeMap::new()
                        },
                        on_expand: {
                            let key = device.key.clone();
                            let source = source.clone();
                            move |_| {
                                let open = expanded.peek().as_ref() == Some(&key);
                                if let Some(input) = source.borrow_mut().as_mut() {
                                    input.stop_listening();
                                }
                                listening.set(None);
                                capture_hint.set(None);
                                expanded.set(if open { None } else { Some(key.clone()) });
                            }
                        },
                        on_listen: {
                            let key = device.key.clone();
                            let source = source.clone();
                            move |target: Option<Target>| {
                                capture_hint.set(None);
                                let mut guard = source.borrow_mut();
                                let Some(input) = guard.as_mut() else {
                                    return;
                                };
                                match target {
                                    // The capture is baselined from where
                                    // this device's controls are resting
                                    // right now, which is what stops a pedal
                                    // at the end of its travel binding
                                    // itself the instant the row opens.
                                    Some(target) if input.listen(&key) => {
                                        listening.set(Some(Listening {
                                            key: key.clone(),
                                            target,
                                        }));
                                    }
                                    _ => {
                                        input.stop_listening();
                                        listening.set(None);
                                    }
                                }
                            }
                        },
                        on_binding: {
                            let key = device.key.clone();
                            move |updated: DeviceBinding| {
                                let mut next = config.peek().clone();
                                *next.device_mut(&key) = updated;
                                persist(config, save_error, next);
                            }
                        },
                        on_feedback: {
                            let key = device.key.clone();
                            move |updated: ForceFeedbackSettings| {
                                let mut next = config.peek().clone();
                                next.force_feedback.insert(key.clone(), updated);
                                persist(config, save_error, next);
                            }
                        },
                        on_extras: {
                            let key = device.key.clone();
                            move |updated: HidExtraSettings| {
                                let mut next = config.peek().clone();
                                next.extras.insert(key.clone(), updated);
                                persist(config, save_error, next);
                            }
                        },
                        on_test: {
                            let key = device.key.clone();
                            let source = source.clone();
                            move |strength: f32| {
                                let mut guard = source.borrow_mut();
                                match guard.as_mut() {
                                    Some(input) => match input.test_rumble(&key, strength) {
                                        Ok(()) => backend_error.set(None),
                                        Err(error) => backend_error.set(Some(error)),
                                    },
                                    None => backend_error
                                        .set(Some("no input backend is open".to_string())),
                                }
                            }
                        },
                        on_reset: {
                            let key = device.key.clone();
                            move |_| {
                                let mut next = config.peek().clone();
                                // Removed rather than emptied: with no entry
                                // at all a gamepad falls back to the mapping
                                // the emulator derives from its layout,
                                // which a stored empty entry could not
                                // express.
                                next.forget(&key);
                                persist(config, save_error, next);
                                listening.set(None);
                            }
                        },
                    }
                }
            }
        }
    }
}

/// Writes the configuration out, keeping the in-memory copy unchanged when
/// the write fails: showing the new setting next to "couldn't save" would
/// tell the player their choice took effect when the next launch will
/// disagree.
fn persist(
    mut config: Signal<ControllerConfig>,
    mut save_error: Signal<Option<String>>,
    next: ControllerConfig,
) {
    match controller_config::save(&next) {
        Ok(()) => {
            save_error.set(None);
            config.set(next);
        }
        Err(error) => save_error.set(Some(error)),
    }
}

/// The rule a captured control produces for the row being listened to.
///
/// Both conversions are `emu_input`'s own, so the threshold an axis-as-button
/// fires at and the transform an axis starts with are computed from how far
/// the control actually travelled rather than from a constant chosen here.
/// That is what makes a pedal that rests at one end of its travel bindable at
/// all: the capture measured its resting position first.
///
/// An axis moved while a *button* row is listening is not a mistake to reject
/// — it is how a clutch pedal becomes a button, and how a HOTAS's slider
/// becomes a shoulder press. A button pressed while an *axis* row is
/// listening is genuinely unusable, a switch having no travel to report, and
/// answers `None`.
fn rule_for(target: Target, control: emu_input::Control) -> Option<Binding> {
    match target {
        Target::Button(button) => Some(control.to_button(button)),
        Target::Axis(axis) => control.to_analog(axis),
    }
}

/// One backend in the radio group.
#[component]
fn BackendOption(
    choice: InputBackendChoice,
    selected: bool,
    description: String,
    on_pick: EventHandler<InputBackendChoice>,
) -> Element {
    rsx! {
        label {
            class: if selected { "ct-backend is-selected" } else { "ct-backend" },
            input {
                r#type: "radio",
                name: "controller-backend",
                value: choice.value(),
                checked: selected,
                onchange: move |_| on_pick.call(choice),
            }
            span { class: "ct-backend-body",
                span { class: "ct-backend-name", "{choice.label()}" }
                span { class: "ct-backend-hint", "{description}" }
            }
        }
    }
}

/// One connected controller: what it is, whether it needs anything, and —
/// when it does — everything needed to make it playable.
#[component]
#[allow(clippy::too_many_arguments)]
fn DeviceCard(
    snapshot: DeviceSnapshot,
    binding: DeviceBinding,
    feedback: ForceFeedbackSettings,
    extras: HidExtraSettings,
    raw_hid: bool,
    /// The backend the *emulator* will open. Not the one this page enumerates
    /// with — see [`ForceFeedbackPanel`], the only thing that reads it.
    emulator_backend: InputBackendChoice,
    expanded: bool,
    /// The RetroPad input this device is currently listening to bind.
    listening: Option<Target>,
    /// Why the last captured control could not be used, if it could not.
    hint: Option<String>,
    axis_values: BTreeMap<u32, f32>,
    on_expand: EventHandler<()>,
    on_listen: EventHandler<Option<Target>>,
    on_binding: EventHandler<DeviceBinding>,
    on_feedback: EventHandler<ForceFeedbackSettings>,
    on_extras: EventHandler<HidExtraSettings>,
    on_test: EventHandler<f32>,
    on_reset: EventHandler<()>,
) -> Element {
    let ready = snapshot.is_ready_out_of_the_box();
    let configured = !binding.bindings.is_empty();
    let has_settings = !controller_config::binding_is_empty(&binding)
        || feedback != ForceFeedbackSettings::default()
        || extras != HidExtraSettings::default();

    rsx! {
        article {
            class: if ready { "ct-device is-ready" } else { "ct-device is-generic" },
            div { class: "ct-device-head",
                div { class: "ct-device-identity",
                    span { class: "ct-device-name", "{snapshot.name}" }
                    if ready {
                        span { class: "ct-badge ct-badge-ready", "Ready" }
                    } else if configured {
                        span { class: "ct-badge ct-badge-configured", "Bound" }
                    } else {
                        span { class: "ct-badge ct-badge-needs", "Needs binding" }
                    }
                }
                div { class: "ct-device-summary",
                    if ready {
                        span {
                            "Gamepad — mapped automatically from its layout and seated on the \
                             first free player port. Nothing to set up."
                        }
                    } else {
                        span {
                            "Wheel, flight or specialist device. "
                            if snapshot.counts_are_final {
                                "{snapshot.buttons} buttons, {snapshot.axes} axes."
                            } else {
                                "{snapshot.buttons} buttons and {snapshot.axes} axes seen so far — \
                                 this backend can't ask the device for its full list, so the \
                                 numbers grow as you touch controls."
                            }
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "cs-button",
                    onclick: move |_| on_expand.call(()),
                    if expanded {
                        "Close"
                    } else if ready {
                        "Change bindings"
                    } else {
                        "Set up"
                    }
                }
            }

            if expanded {
                div { class: "ct-device-body",
                    if ready {
                        p { class: "cs-pref-hint",
                            "This pad already works. Anything you change here replaces the \
                             automatic mapping for every game; “Reset this controller” puts it \
                             back."
                        }
                    }

                    PortRow {
                        port: binding.port,
                        on_change: {
                            let binding = binding.clone();
                            move |port: Option<u32>| {
                                let mut next = binding.clone();
                                next.port = port;
                                on_binding.call(next);
                            }
                        },
                    }

                    if let Some(message) = hint.as_ref() {
                        p { class: "cs-inherit-warning", role: "status", "{message}" }
                    }

                    h3 { class: "ct-section-title", "Buttons" }
                    div { class: "ct-bindings",
                        for button in BUTTON_ROWS {
                            ButtonBindingRow {
                                key: "{Target::Button(button).slug()}",
                                button,
                                rule: controller_config::rule_for_button(&binding, button).copied(),
                                source_text: describe(
                                    &snapshot,
                                    controller_config::rule_for_button(&binding, button),
                                ),
                                listening: listening == Some(Target::Button(button)),
                                raw: raw_for_button(&binding, button, &axis_values),
                                on_listen: move |listen: bool| {
                                    on_listen.call(listen.then_some(Target::Button(button)));
                                },
                                on_clear: {
                                    let binding = binding.clone();
                                    move |_| {
                                        let mut next = binding.clone();
                                        controller_config::clear_button(&mut next, button);
                                        on_binding.call(next);
                                    }
                                },
                                on_threshold: {
                                    let binding = binding.clone();
                                    move |value: f32| {
                                        let mut next = binding.clone();
                                        if controller_config::set_threshold(&mut next, button, value) {
                                            on_binding.call(next);
                                        }
                                    }
                                },
                            }
                        }
                    }

                    h3 { class: "ct-section-title", "Sticks, wheels and pedals" }
                    div { class: "ct-bindings",
                        for axis in AXIS_ROWS {
                            AxisBindingRow {
                                key: "{Target::Axis(axis).slug()}",
                                axis,
                                rule: controller_config::rule_for_axis(&binding, axis).copied(),
                                source_text: describe(
                                    &snapshot,
                                    controller_config::rule_for_axis(&binding, axis),
                                ),
                                listening: listening == Some(Target::Axis(axis)),
                                raw: raw_for_axis(&binding, axis, &axis_values),
                                on_listen: move |listen: bool| {
                                    on_listen.call(listen.then_some(Target::Axis(axis)));
                                },
                                on_clear: {
                                    let binding = binding.clone();
                                    move |_| {
                                        let mut next = binding.clone();
                                        controller_config::clear_axis(&mut next, axis);
                                        on_binding.call(next);
                                    }
                                },
                                on_tune: {
                                    let binding = binding.clone();
                                    move |transform: AxisTransform| {
                                        let mut next = binding.clone();
                                        if controller_config::tune_axis(&mut next, axis, transform) {
                                            on_binding.call(next);
                                        }
                                    }
                                },
                            }
                        }
                    }

                    ForceFeedbackPanel {
                        haptics: snapshot.haptics,
                        generic: !ready,
                        emulator_backend,
                        settings: feedback,
                        on_change: move |updated: ForceFeedbackSettings| {
                            on_feedback.call(updated)
                        },
                        on_test: move |strength: f32| on_test.call(strength),
                    }

                    ExtrasPanel {
                        probe: snapshot.extras,
                        raw_hid,
                        port: binding.port,
                        settings: extras,
                        on_change: move |updated: HidExtraSettings| on_extras.call(updated),
                    }

                    if has_settings {
                        div { class: "ct-device-footer",
                            button {
                                r#type: "button",
                                class: "cs-button cs-button-quiet",
                                onclick: move |_| on_reset.call(()),
                                "Reset this controller"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The live reading behind a button row, when that row is fed by an axis —
/// which is the only case where a button has anything to preview.
fn raw_for_button(
    binding: &DeviceBinding,
    button: RetroButton,
    values: &BTreeMap<u32, f32>,
) -> Option<f32> {
    match controller_config::rule_for_button(binding, button) {
        Some(Binding::AxisButton { axis, .. }) => values.get(axis).copied(),
        _ => None,
    }
}

fn raw_for_axis(
    binding: &DeviceBinding,
    target: AnalogAxis,
    values: &BTreeMap<u32, f32>,
) -> Option<f32> {
    match controller_config::rule_for_axis(binding, target) {
        Some(Binding::Axis { axis, .. }) => values.get(axis).copied(),
        _ => None,
    }
}

/// Which player port this device drives.
#[component]
fn PortRow(port: Option<u32>, on_change: EventHandler<Option<u32>>) -> Element {
    let players = MAX_PLAYERS as u32;
    rsx! {
        div { class: "ct-port-row",
            label { r#for: "ct-port", class: "cs-pref-label", "Player" }
            select {
                id: "ct-port",
                class: "cs-pref-select",
                onchange: move |evt| {
                    let value = evt.value();
                    on_change.call(value.parse::<u32>().ok().map(|player| player - 1));
                },
                option {
                    value: "",
                    selected: port.is_none(),
                    "Automatic — first free port"
                }
                for player in 1..=players {
                    option {
                        key: "{player}",
                        value: "{player}",
                        selected: port == Some(player - 1),
                        "Player {player}"
                    }
                }
            }
            p { class: "cs-pref-hint",
                "A device left on automatic takes the first free port and keeps it across a \
                 replug. Pin one when two people always sit in the same seats, or when a \
                 wheel and a set of pedals have to drive the same player."
            }
        }
    }
}

/// One RetroPad button, what presses it, and — where an axis presses it —
/// how far that axis has to travel.
#[component]
fn ButtonBindingRow(
    button: RetroButton,
    rule: Option<Binding>,
    /// What the bound control is called on this particular device, resolved
    /// by the caller because only it has the device's layout.
    source_text: String,
    listening: bool,
    raw: Option<f32>,
    on_listen: EventHandler<bool>,
    on_clear: EventHandler<()>,
    on_threshold: EventHandler<f32>,
) -> Element {
    let threshold = match rule {
        Some(Binding::AxisButton { threshold, .. }) => Some(threshold),
        _ => None,
    };
    let half = match rule {
        Some(Binding::AxisButton { half, .. }) => Some(half),
        _ => None,
    };

    rsx! {
        div { class: if listening { "ct-row is-listening" } else { "ct-row" },
            div { class: "ct-row-head",
                span { class: "ct-row-label", "{controller_config::button_label(button)}" }
                span { class: "ct-row-source",
                    if listening {
                        "Press a button, or move an axis…"
                    } else {
                        "{source_text}"
                    }
                }
                div { class: "ct-row-actions",
                    button {
                        r#type: "button",
                        class: if listening { "cs-button cs-button-quiet" } else { "cs-button" },
                        onclick: move |_| on_listen.call(!listening),
                        if listening { "Cancel" } else { "Bind" }
                    }
                    if rule.is_some() {
                        button {
                            r#type: "button",
                            class: "cs-button cs-button-quiet",
                            onclick: move |_| on_clear.call(()),
                            "Clear"
                        }
                    }
                }
            }

            if let (Some(threshold), Some(half)) = (threshold, half) {
                div { class: "ct-row-detail",
                    label { class: "ct-slider",
                        span { "Presses at {percent(threshold)}% travel" }
                        input {
                            r#type: "range",
                            min: "5",
                            max: "100",
                            value: "{percent(threshold)}",
                            oninput: move |evt| {
                                if let Ok(value) = evt.value().parse::<f32>() {
                                    on_threshold.call(value / 100.0);
                                }
                            },
                        }
                    }
                    if let Some(raw) = raw {
                        TravelMeter {
                            travel: half.travel(raw),
                            marker: Some(threshold),
                        }
                    }
                }
            }
        }
    }
}

/// One RetroPad analog axis: what drives it, and how that reading is shaped
/// on the way through.
#[component]
fn AxisBindingRow(
    axis: AnalogAxis,
    rule: Option<Binding>,
    source_text: String,
    listening: bool,
    raw: Option<f32>,
    on_listen: EventHandler<bool>,
    on_clear: EventHandler<()>,
    on_tune: EventHandler<AxisTransform>,
) -> Element {
    let transform = match rule {
        Some(Binding::Axis { transform, .. }) => Some(transform),
        _ => None,
    };

    rsx! {
        div { class: if listening { "ct-row is-listening" } else { "ct-row" },
            div { class: "ct-row-head",
                span { class: "ct-row-label",
                    "{controller_config::axis_label(axis)}"
                    span { class: "ct-row-note", " — {controller_config::axis_hint(axis)}" }
                }
                span { class: "ct-row-source",
                    if listening {
                        "Move the control you want…"
                    } else {
                        "{source_text}"
                    }
                }
                div { class: "ct-row-actions",
                    button {
                        r#type: "button",
                        class: if listening { "cs-button cs-button-quiet" } else { "cs-button" },
                        onclick: move |_| on_listen.call(!listening),
                        if listening { "Cancel" } else { "Bind" }
                    }
                    if rule.is_some() {
                        button {
                            r#type: "button",
                            class: "cs-button cs-button-quiet",
                            onclick: move |_| on_clear.call(()),
                            "Clear"
                        }
                    }
                }
            }

            if let Some(transform) = transform {
                AxisTuning {
                    transform,
                    raw,
                    on_change: move |updated: AxisTransform| on_tune.call(updated),
                }
            }
        }
    }
}

/// Deadzone, saturation, curve, sensitivity and inversion for one bound
/// axis, with the live reading beside them.
#[component]
fn AxisTuning(
    transform: AxisTransform,
    raw: Option<f32>,
    on_change: EventHandler<AxisTransform>,
) -> Element {
    let exponent = controller_config::curve_exponent(transform.curve);
    rsx! {
        div { class: "ct-row-detail ct-tuning",
            label { class: "ct-slider",
                span { "Deadzone {percent(transform.deadzone)}%" }
                input {
                    r#type: "range",
                    min: "0",
                    max: "60",
                    value: "{percent(transform.deadzone)}",
                    oninput: move |evt| {
                        if let Ok(value) = evt.value().parse::<f32>() {
                            on_change.call(AxisTransform { deadzone: value / 100.0, ..transform });
                        }
                    },
                }
                span { class: "ct-slider-hint",
                    "Leave a pedal or a throttle at zero — its resting position is a reading \
                     you are using. Raise it for a worn stick that drifts."
                }
            }

            label { class: "ct-slider",
                span { "Full deflection at {percent(transform.saturation)}%" }
                input {
                    r#type: "range",
                    min: "40",
                    max: "100",
                    value: "{percent(transform.saturation)}",
                    oninput: move |evt| {
                        if let Ok(value) = evt.value().parse::<f32>() {
                            on_change.call(AxisTransform { saturation: value / 100.0, ..transform });
                        }
                    },
                }
                span { class: "ct-slider-hint",
                    "How far the control has to travel to count as all the way. Lower it for \
                     hardware that never quite reaches its own end stop."
                }
            }

            label { class: "ct-slider",
                span { "Response curve {exponent:.2}" }
                input {
                    r#type: "range",
                    min: "40",
                    max: "300",
                    value: "{(exponent * 100.0).round() as i32}",
                    oninput: move |evt| {
                        if let Ok(value) = evt.value().parse::<f32>() {
                            on_change.call(AxisTransform {
                                curve: controller_config::curve_from_exponent(value / 100.0),
                                ..transform
                            });
                        }
                    },
                }
                span { class: "ct-slider-hint",
                    "Above 1.00 the control is finer near centre and coarser at full lock, \
                     which is what a wheel wants. Below 1.00 is the reverse. 1.00 is straight \
                     through."
                }
            }

            label { class: "ct-slider",
                span { "Sensitivity {transform.sensitivity:.2}×" }
                input {
                    r#type: "range",
                    min: "25",
                    max: "300",
                    value: "{(transform.sensitivity * 100.0).round() as i32}",
                    oninput: move |evt| {
                        if let Ok(value) = evt.value().parse::<f32>() {
                            on_change.call(AxisTransform {
                                sensitivity: value / 100.0,
                                ..transform
                            });
                        }
                    },
                }
            }

            label { class: "ct-checkbox",
                input {
                    r#type: "checkbox",
                    checked: transform.invert,
                    onchange: move |evt| {
                        on_change.call(AxisTransform { invert: evt.checked(), ..transform });
                    },
                }
                span { "Invert — the control reads backwards" }
            }

            if let Some(raw) = raw {
                div { class: "ct-preview",
                    span { class: "ct-preview-label", "Live" }
                    AxisMeter { value: transform.apply(raw) }
                    span { class: "ct-preview-value", "{transform.apply(raw):+.2}" }
                }
            } else {
                p { class: "cs-muted", "Move the control to see what the game will read." }
            }
        }
    }
}

/// A centre-anchored bar showing what the game receives from an axis.
#[component]
fn AxisMeter(value: f32) -> Element {
    let value = value.clamp(-1.0, 1.0);
    let width = (value.abs() * 50.0).round() as i32;
    let left = if value < 0.0 { 50 - width } else { 50 };
    rsx! {
        div { class: "ct-meter",
            div { class: "ct-meter-centre" }
            div {
                class: "ct-meter-fill",
                style: "left: {left}%; width: {width}%;",
            }
        }
    }
}

/// A one-directional bar showing how far into one half of an axis a control
/// has travelled, with the point the button fires marked on it.
#[component]
fn TravelMeter(travel: f32, marker: Option<f32>) -> Element {
    let width = (travel.clamp(0.0, 1.0) * 100.0).round() as i32;
    rsx! {
        div { class: "ct-meter ct-meter-travel",
            div { class: "ct-meter-fill", style: "left: 0%; width: {width}%;" }
            if let Some(marker) = marker {
                div {
                    class: "ct-meter-marker",
                    style: "left: {percent(marker)}%;",
                }
            }
        }
    }
}

/// Force feedback for one device, drawn from what the device reports it can
/// do and never from what its category usually has.
#[component]
fn ForceFeedbackPanel(
    haptics: HapticSupport,
    /// Whether this is a wheel or specialist device rather than a pad.
    generic: bool,
    /// The backend the emulator will open, which decides whether the wheel
    /// effect controls are reachable at all — see [`show_effects`].
    emulator_backend: InputBackendChoice,
    settings: ForceFeedbackSettings,
    on_change: EventHandler<ForceFeedbackSettings>,
    on_test: EventHandler<f32>,
) -> Element {
    // A device with no motor gets no section at all: an empty "Force
    // feedback" heading reads as something broken rather than as something
    // absent.
    if haptics.is_none() {
        return rsx! { Fragment {} };
    }

    let conditions = haptics == HapticSupport::Conditions;
    let effects = show_effects(haptics, generic, emulator_backend);

    rsx! {
        div { class: "ct-panel",
            h3 { class: "ct-section-title", "Force feedback" }

            label { class: "ct-checkbox",
                input {
                    r#type: "checkbox",
                    checked: settings.enabled,
                    onchange: move |evt| {
                        on_change.call(ForceFeedbackSettings { enabled: evt.checked(), ..settings });
                    },
                }
                span { "Let games drive this controller's motors" }
            }

            if settings.enabled {
                label { class: "ct-slider",
                    span {
                        if conditions {
                            "Overall strength {percent(settings.strength)}%"
                        } else {
                            "Rumble strength {percent(settings.strength)}%"
                        }
                    }
                    input {
                        r#type: "range",
                        min: "0",
                        max: "100",
                        value: "{percent(settings.strength)}",
                        oninput: move |evt| {
                            if let Ok(value) = evt.value().parse::<f32>() {
                                on_change.call(ForceFeedbackSettings {
                                    strength: value / 100.0,
                                    ..settings
                                });
                            }
                        },
                    }
                }

                div { class: "ct-row-actions",
                    button {
                        r#type: "button",
                        class: "cs-button",
                        onclick: move |_| on_test.call(settings.strength),
                        "Test"
                    }
                    span { class: "cs-muted",
                        "Runs the motors for a moment at this strength."
                    }
                }

                if effects {
                    if conditions {
                        p { class: "cs-pref-hint",
                            "This device reports the effects below. Turn one off and games \
                             never send it — useful when a wheel renders one of them badly."
                        }
                    } else {
                        p { class: "cs-pref-hint",
                            "These are permissions, not a list of what your wheel has: gilrs \
                             can't ask a device which effects it renders, so this page can't \
                             show you. SDL2 — which is what will be driving it — checks every \
                             effect against the device's own list before sending it, and skips \
                             anything the wheel hasn't got. Turn one off to stop games sending \
                             it at all, which is what to do when a wheel renders one badly."
                        }
                    }
                    div { class: "ct-effects",
                        EffectToggle {
                            label: "Constant force".to_string(),
                            hint: "The sustained pull of grip loading up in a corner."
                                .to_string(),
                            on: settings.constant,
                            on_change: move |on: bool| {
                                on_change.call(ForceFeedbackSettings { constant: on, ..settings })
                            },
                        }
                        EffectToggle {
                            label: "Periodic".to_string(),
                            hint: "Kerbs, rumble strips, engine vibration.".to_string(),
                            on: settings.periodic,
                            on_change: move |on: bool| {
                                on_change.call(ForceFeedbackSettings { periodic: on, ..settings })
                            },
                        }
                        EffectToggle {
                            label: "Spring".to_string(),
                            hint: "Force pulling back towards centre, stronger the further \
                                   you turn."
                                .to_string(),
                            on: settings.spring,
                            on_change: move |on: bool| {
                                on_change.call(ForceFeedbackSettings { spring: on, ..settings })
                            },
                        }
                        EffectToggle {
                            label: "Damper".to_string(),
                            hint: "Resistance proportional to how fast you turn.".to_string(),
                            on: settings.damper,
                            on_change: move |on: bool| {
                                on_change.call(ForceFeedbackSettings { damper: on, ..settings })
                            },
                        }
                        EffectToggle {
                            label: "Friction".to_string(),
                            hint: "A constant resistance to movement.".to_string(),
                            on: settings.friction,
                            on_change: move |on: bool| {
                                on_change.call(ForceFeedbackSettings { friction: on, ..settings })
                            },
                        }
                        EffectToggle {
                            label: "Inertia".to_string(),
                            hint: "Resistance proportional to acceleration.".to_string(),
                            on: settings.inertia,
                            on_change: move |on: bool| {
                                on_change.call(ForceFeedbackSettings { inertia: on, ..settings })
                            },
                        }
                    }

                    div { class: "ct-autocentre",
                        label { class: "ct-checkbox",
                            input {
                                r#type: "checkbox",
                                checked: settings.autocentre.is_some(),
                                onchange: move |evt| {
                                    on_change.call(ForceFeedbackSettings {
                                        autocentre: evt.checked().then_some(0.0),
                                        ..settings
                                    });
                                },
                            }
                            span { "Set the self-centring force myself" }
                        }
                        if let Some(autocentre) = settings.autocentre {
                            label { class: "ct-slider",
                                span { "Self-centring {percent(autocentre)}%" }
                                input {
                                    r#type: "range",
                                    min: "0",
                                    max: "100",
                                    value: "{percent(autocentre)}",
                                    oninput: move |evt| {
                                        if let Ok(value) = evt.value().parse::<f32>() {
                                            on_change.call(ForceFeedbackSettings {
                                                autocentre: Some(value / 100.0),
                                                ..settings
                                            });
                                        }
                                    },
                                }
                                span { class: "ct-slider-hint",
                                    "Zero turns the driver's own centring spring off, which is \
                                     what a game sending its own spring effect needs — two \
                                     springs fight each other."
                                }
                            }
                        } else {
                            p { class: "cs-muted",
                                "Left as your wheel's driver has it."
                            }
                        }
                    }
                } else if generic {
                    p { class: "cs-pref-hint",
                        "Wheels also render spring, damper, friction, inertia and a \
                         self-centring force, and gilrs can drive none of them — it exposes \
                         vibration and nothing else, whatever the hardware can do. Choose \
                         SDL2 above and those controls appear here."
                    }
                }
            }
        }
    }
}

/// Whether to draw the constant, periodic and condition toggles and the
/// autocentre slider — the controls a wheel needs and a pad has no use for.
///
/// Two ways to earn them, and the second is why this is a function rather
/// than one comparison:
///
/// 1. The device *reports* condition effects. Only an SDL2 haptic device
///    ever does, and this page enumerates through gilrs, so on this build
///    the answer is never yes. It is honoured anyway because the answer is
///    the device's, and a page that ignored it would be gating on the
///    backend instead of on the hardware.
/// 2. The device is a wheel or similar with a motor, *and* SDL2 is what will
///    be driving it when a game runs. gilrs cannot ask a device for its
///    effect list — that is a documented limit of the library, not something
///    another poll would settle — so waiting for a capability answer here
///    means these controls never appear at all, for anyone.
///
/// The second case does not claim the hardware has the effects, and the
/// panel says so: these are stored *permissions*, and SDL2's haptic layer
/// checks each effect against the device's own query mask before it reaches
/// the driver. An effect enabled on a wheel that cannot render it is
/// therefore never sent, rather than sent and misbehaving — which is what
/// makes offering the switch honest rather than a guess.
///
/// A pad never earns them either way: it has one vibration interface, and
/// six switches over it would be six ways to turn rumble off.
fn show_effects(
    haptics: HapticSupport,
    generic: bool,
    emulator_backend: InputBackendChoice,
) -> bool {
    if haptics.is_none() {
        return false;
    }
    haptics == HapticSupport::Conditions
        || (generic && emulator_backend == InputBackendChoice::Sdl2)
}

/// One force-feedback effect the device says it can render.
#[component]
fn EffectToggle(label: String, hint: String, on: bool, on_change: EventHandler<bool>) -> Element {
    rsx! {
        label { class: "ct-checkbox",
            input {
                r#type: "checkbox",
                checked: on,
                onchange: move |evt| on_change.call(evt.checked()),
            }
            span {
                span { class: "ct-effect-name", "{label}" }
                span { class: "ct-slider-hint", "{hint}" }
            }
        }
    }
}

/// The extras a raw-HID connection reaches on this particular model.
///
/// Drawn from `emu_input_hid`'s probe and nothing else: a control appears
/// only where the probe says this model has the hardware *and* a profile
/// there drives it.
#[component]
fn ExtrasPanel(
    probe: Extras,
    raw_hid: bool,
    /// The player port this pad is pinned to, which decides the colour the
    /// light bar starts on. `None` — the automatic seat — starts on player
    /// one's.
    port: Option<u32>,
    settings: HidExtraSettings,
    on_change: EventHandler<HidExtraSettings>,
) -> Element {
    if probe.is_undetermined() {
        return rsx! {
            div { class: "ct-panel",
                h3 { class: "ct-section-title", "Controller extras" }
                p { class: "cs-muted",
                    "This is a wireless adaptor. What the pad paired to it can do isn't known \
                     until the pad connects."
                }
            }
        };
    }

    if !probe.has_settings() {
        return rsx! { Fragment {} };
    }

    let model = probe.model.unwrap_or("This controller");

    if !raw_hid {
        return rsx! {
            div { class: "ct-panel",
                h3 { class: "ct-section-title", "Controller extras" }
                p { class: "cs-muted",
                    "{model} has extras StreamIt can drive — turn on raw HID access at the top \
                     of this page to configure them."
                }
            }
        };
    }

    rsx! {
        div { class: "ct-panel",
            h3 { class: "ct-section-title", "{model} extras" }
            p { class: "cs-pref-hint",
                "Applied when a game starts: these need the direct connection the emulator \
                 opens."
            }

            if probe.lightbar.is_available() {
                div { class: "ct-extra",
                    label { class: "ct-checkbox",
                        input {
                            r#type: "checkbox",
                            checked: settings.lightbar.is_some(),
                            onchange: move |evt| {
                                on_change.call(HidExtraSettings {
                                    lightbar: evt
                                        .checked()
                                        .then(|| Rgb::for_player(port.unwrap_or(0))),
                                    ..settings
                                });
                            },
                        }
                        span { "Set the light bar colour" }
                    }
                    if let Some(colour) = settings.lightbar {
                        input {
                            r#type: "color",
                            value: "{colour.to_hex()}",
                            oninput: move |evt| {
                                if let Some(colour) = Rgb::parse_hex(&evt.value()) {
                                    on_change.call(HidExtraSettings {
                                        lightbar: Some(colour),
                                        ..settings
                                    });
                                }
                            },
                        }
                    } else {
                        span { class: "cs-muted", "Left as the pad has it." }
                    }
                }
            }

            if probe.player_indicator.is_available() {
                label { class: "ct-checkbox",
                    input {
                        r#type: "checkbox",
                        checked: settings.player_indicator,
                        onchange: move |evt| {
                            on_change.call(HidExtraSettings {
                                player_indicator: evt.checked(),
                                ..settings
                            });
                        },
                    }
                    span { "Show this pad's player number on its LEDs" }
                }
            }

            if probe.mic_led.is_available() {
                label { class: "ct-checkbox",
                    input {
                        r#type: "checkbox",
                        checked: settings.mic_led,
                        onchange: move |evt| {
                            on_change.call(HidExtraSettings { mic_led: evt.checked(), ..settings });
                        },
                    }
                    span { "Light the microphone-mute ring" }
                }
            }

            if probe.adaptive_triggers.is_available() {
                div { class: "ct-triggers",
                    TriggerRow {
                        title: "Left trigger".to_string(),
                        id: "ct-trigger-left".to_string(),
                        effect: settings.trigger_left,
                        on_change: move |effect: TriggerEffect| {
                            on_change.call(HidExtraSettings { trigger_left: effect, ..settings });
                        },
                    }
                    TriggerRow {
                        title: "Right trigger".to_string(),
                        id: "ct-trigger-right".to_string(),
                        effect: settings.trigger_right,
                        on_change: move |effect: TriggerEffect| {
                            on_change.call(HidExtraSettings { trigger_right: effect, ..settings });
                        },
                    }
                }
                p { class: "cs-pref-hint",
                    "A game that drives the triggers itself overrides this; it is the resting \
                     behaviour for games that don't."
                }
            }

            ReadOnlyFacts { probe }
        }
    }
}

/// The hardware the probe found that this screen has no setting for.
///
/// Stated rather than silently omitted: a player who can see that StreamIt
/// knows about the touchpad and the motion sensors is not left wondering
/// whether the pad was recognised at all.
#[component]
fn ReadOnlyFacts(probe: Extras) -> Element {
    let mut facts: Vec<&'static str> = Vec::new();
    if probe.touchpad.is_available() {
        facts.push("touchpad");
    }
    if probe.motion.is_available() {
        facts.push("motion sensors");
    }
    if probe.battery.is_available() {
        facts.push("battery level");
    }
    if facts.is_empty() {
        return rsx! { Fragment {} };
    }
    let list = facts.join(", ");
    rsx! {
        p { class: "cs-muted",
            "Also read from this pad, with nothing to configure: {list}."
        }
    }
}

/// One adaptive trigger's resistance profile.
///
/// The modes offered are the ones `emu_input_hid`'s own validator accepts for
/// this hardware, so the picker cannot store a setting the pad's firmware
/// would refuse. That crate owns the zone and step constraints; asking it is
/// the only way to stay in step with them.
#[component]
fn TriggerRow(
    title: String,
    id: String,
    effect: TriggerEffect,
    on_change: EventHandler<TriggerEffect>,
) -> Element {
    let presets: Vec<TriggerEffect> = TriggerEffect::presets()
        .into_iter()
        .filter(|preset| preset.to_hid().validate().is_ok())
        .collect();
    rsx! {
        div { class: "ct-trigger",
            label { r#for: "{id}", class: "cs-pref-label", "{title}" }
            select {
                id: "{id}",
                class: "cs-pref-select",
                onchange: {
                    let presets = presets.clone();
                    move |evt: FormEvent| {
                        let value = evt.value();
                        if let Some(picked) = presets.iter().find(|preset| preset.mode() == value) {
                            on_change.call(*picked);
                        }
                    }
                },
                for preset in presets.clone() {
                    option {
                        key: "{preset.mode()}",
                        value: "{preset.mode()}",
                        selected: preset.mode() == effect.mode(),
                        "{preset.label()}"
                    }
                }
            }
            if let Some(strength) = effect.strength() {
                label { class: "ct-slider",
                    span { "Strength {strength} of 8" }
                    input {
                        r#type: "range",
                        min: "0",
                        max: "8",
                        value: "{strength}",
                        oninput: move |evt| {
                            if let Ok(value) = evt.value().parse::<u8>() {
                                on_change.call(effect.with_strength(value));
                            }
                        },
                    }
                }
            }
        }
    }
}

/// A slider's value as whole percent, which is both what the control emits
/// and what the label reads.
fn percent(value: f32) -> i32 {
    (value.clamp(0.0, 1.0) * 100.0).round() as i32
}

/// What a row says about the rule feeding it.
///
/// Names are resolved against *this device's* layout, because an index only
/// means a position on a device whose layout the backend knows. Where it does
/// not, the number carries the platform's own code for a control nothing has
/// mapped, and calling that "button 3" would invite a player to look for a 3
/// on their wheel.
fn describe(snapshot: &DeviceSnapshot, rule: Option<&Binding>) -> String {
    match rule {
        None => "Not bound".to_string(),
        Some(Binding::Button {
            source: Digital::Button(index),
            ..
        }) => snapshot.button_name(*index),
        Some(Binding::Button {
            source: Digital::Hat { hat, direction },
            ..
        }) => format!(
            "hat {hat} {}",
            controller_config::hat_direction_label(*direction)
        ),
        Some(Binding::Axis { axis, transform, .. }) => {
            let mut text = snapshot.axis_name(*axis);
            if transform.invert {
                text.push_str(", inverted");
            }
            text
        }
        Some(Binding::AxisButton { axis, half, .. }) => format!(
            "{}, {}",
            snapshot.axis_name(*axis),
            controller_config::half_label(*half)
        ),
        Some(Binding::HatDpad { hat }) => format!("hat {hat} drives the d-pad"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller_config::AxisHalf;
    use crate::input_devices::Availability;
    use emu_input::{AxisTravel, Control};

    fn snapshot(class: input_devices::DeviceClass) -> DeviceSnapshot {
        DeviceSnapshot {
            id: emu_input::DeviceId(1),
            key: DeviceKey("usb:046d:c24f".to_string()),
            name: "G29 Driving Force Racing Wheel".to_string(),
            class,
            buttons: 0,
            axes: 0,
            hats: 0,
            counts_are_final: class == input_devices::DeviceClass::Gamepad,
            haptics: HapticSupport::Rumble,
            extras: Extras::unknown(),
            known_buttons: Vec::new(),
            known_axes: Vec::new(),
            profile: None,
        }
    }

    /// A wheel resting hard against one end of its travel, pushed the other
    /// way — the case a naive capture gets wrong.
    fn pedal_travel() -> AxisTravel {
        AxisTravel {
            axis: 300,
            half: AxisHalf::Positive,
            rest: -1.0,
            extreme: 1.0,
        }
    }

    #[test]
    fn pressing_a_button_binds_it_to_the_button_row() {
        let rule = rule_for(Target::Button(RetroButton::A), Control::Button(261));
        assert_eq!(
            rule,
            Some(Binding::Button {
                source: Digital::Button(261),
                button: RetroButton::A,
            })
        );
    }

    #[test]
    fn a_hat_edge_binds_to_a_button_row() {
        let rule = rule_for(
            Target::Button(RetroButton::Up),
            Control::Hat {
                hat: 0,
                direction: controller_config::HatDirection::Up,
            },
        );
        assert!(matches!(
            rule,
            Some(Binding::Button {
                source: Digital::Hat { hat: 0, .. },
                button: RetroButton::Up
            })
        ));
    }

    /// A pedal used as a button is a normal thing to want, and the threshold
    /// has to come from how far it actually moved. A pedal that rests at one
    /// end has a midpoint of zero, and a threshold of zero is met by an axis
    /// sitting still — so this asserts the rule is armed above rest, not at
    /// it.
    #[test]
    fn an_axis_can_press_a_button_and_fires_above_its_resting_position() {
        let rule = rule_for(
            Target::Button(RetroButton::R2),
            Control::Axis(pedal_travel()),
        );
        let Some(Binding::AxisButton {
            axis,
            half,
            threshold,
            button,
        }) = rule
        else {
            panic!("expected an axis-to-button rule, got {rule:?}");
        };
        assert_eq!(axis, 300);
        assert_eq!(half, AxisHalf::Positive);
        assert_eq!(button, RetroButton::R2);
        assert!(threshold > 0.05, "a pedal at rest would press the button");
        assert!(threshold <= 1.0);
    }

    /// The whole point of binding a pedal: it must not arrive with a
    /// deadzone, because a deadzone eats the first fraction of its travel and
    /// the brake does nothing until it is a fifth of the way down.
    #[test]
    fn an_axis_with_no_centre_is_bound_without_a_deadzone() {
        let rule = rule_for(Target::Axis(AnalogAxis::RightY), Control::Axis(pedal_travel()));
        let Some(Binding::Axis { transform, .. }) = rule else {
            panic!("expected an analog rule, got {rule:?}");
        };
        assert_eq!(transform.deadzone, 0.0);
    }

    /// A stick, by contrast, must get one, or a worn one reads as constant
    /// drift.
    #[test]
    fn an_axis_that_rests_at_centre_is_bound_with_a_deadzone() {
        let rule = rule_for(
            Target::Axis(AnalogAxis::LeftX),
            Control::Axis(AxisTravel {
                axis: 0,
                half: AxisHalf::Positive,
                rest: 0.0,
                extreme: 1.0,
            }),
        );
        let Some(Binding::Axis { transform, .. }) = rule else {
            panic!("expected an analog rule, got {rule:?}");
        };
        assert!(transform.deadzone > 0.0);
    }

    #[test]
    fn a_button_cannot_drive_an_analog_row() {
        assert_eq!(rule_for(Target::Axis(AnalogAxis::LeftX), Control::Button(4)), None);
        assert_eq!(
            rule_for(
                Target::Axis(AnalogAxis::LeftX),
                Control::Hat {
                    hat: 0,
                    direction: controller_config::HatDirection::Left,
                }
            ),
            None
        );
    }

    #[test]
    fn an_unbound_row_says_so_and_a_bound_one_names_the_control() {
        let device = snapshot(input_devices::DeviceClass::Generic);
        assert_eq!(describe(&device, None), "Not bound");
        assert_eq!(
            describe(
                &device,
                Some(&Binding::Button {
                    source: Digital::Button(0),
                    button: RetroButton::A,
                })
            ),
            "bottom face button"
        );
    }

    /// A control the layout has no position for must show the device's own
    /// code, never a number a player would go looking for on the hardware.
    #[test]
    fn an_unmapped_control_is_described_by_its_device_code() {
        let device = snapshot(input_devices::DeviceClass::Generic);
        let index = 256 + 7;
        assert_eq!(
            describe(
                &device,
                Some(&Binding::Button {
                    source: Digital::Button(index),
                    button: RetroButton::A,
                })
            ),
            "button, device code 7"
        );
    }

    #[test]
    fn an_inverted_axis_says_so_in_its_row() {
        let device = snapshot(input_devices::DeviceClass::Generic);
        let rule = Binding::Axis {
            axis: 0,
            target: AnalogAxis::LeftX,
            transform: AxisTransform {
                invert: true,
                ..AxisTransform::direct()
            },
        };
        assert_eq!(
            describe(&device, Some(&rule)),
            "left stick, horizontal, inverted"
        );
    }

    #[test]
    fn a_generic_device_needs_binding_and_a_gamepad_does_not() {
        assert!(!snapshot(input_devices::DeviceClass::Generic).is_ready_out_of_the_box());
        assert!(snapshot(input_devices::DeviceClass::Gamepad).is_ready_out_of_the_box());
    }

    /// Every row's slug keys a DOM element, so two rows sharing one would
    /// make the second unreachable.
    #[test]
    fn every_row_target_has_its_own_slug() {
        let mut slugs: Vec<&str> = BUTTON_ROWS
            .iter()
            .map(|b| Target::Button(*b).slug())
            .collect();
        slugs.extend(AXIS_ROWS.iter().map(|a| Target::Axis(*a).slug()));
        let count = slugs.len();
        slugs.sort_unstable();
        slugs.dedup();
        assert_eq!(slugs.len(), count);
    }

    /// The extras panel must not draw a control for a feature the probe has
    /// not settled, and must not draw one for a feature the model lacks.
    #[test]
    fn an_unsettled_or_absent_feature_is_never_offered() {
        assert!(!Availability::Undetermined.is_available());
        assert!(!Availability::Unavailable.is_available());
        assert!(Availability::Available.is_available());
        assert!(!Extras::unknown().has_settings());
    }

    /// A pad has one vibration interface and nothing else, so the wheel
    /// controls must never appear on one — under either backend.
    #[test]
    fn a_pad_is_never_offered_a_wheels_effect_switches() {
        for backend in [InputBackendChoice::Gilrs, InputBackendChoice::Sdl2] {
            assert!(!show_effects(HapticSupport::Rumble, false, backend));
        }
    }

    /// A device with no motor gets nothing at all, whatever it is.
    #[test]
    fn a_device_with_no_motor_is_offered_nothing() {
        for backend in [InputBackendChoice::Gilrs, InputBackendChoice::Sdl2] {
            assert!(!show_effects(HapticSupport::None, true, backend));
            assert!(!show_effects(HapticSupport::None, false, backend));
        }
    }

    /// gilrs exposes vibration and nothing else, so a wheel bound under it
    /// is told to switch backends rather than shown switches that could not
    /// reach the hardware.
    #[test]
    fn a_wheel_under_gilrs_is_not_offered_effects_it_could_not_reach() {
        assert!(!show_effects(
            HapticSupport::Rumble,
            true,
            InputBackendChoice::Gilrs
        ));
    }

    /// …and under SDL2 it is, because otherwise the controls are
    /// unreachable for everyone: gilrs cannot answer the capability question
    /// and never will.
    #[test]
    fn a_wheel_under_sdl2_can_be_configured() {
        assert!(show_effects(
            HapticSupport::Rumble,
            true,
            InputBackendChoice::Sdl2
        ));
    }

    /// A device that genuinely reports condition effects earns them from the
    /// hardware answer alone, with no backend clause.
    #[test]
    fn a_device_reporting_conditions_is_offered_them_whatever_is_selected() {
        for backend in [InputBackendChoice::Gilrs, InputBackendChoice::Sdl2] {
            assert!(show_effects(HapticSupport::Conditions, true, backend));
            assert!(show_effects(HapticSupport::Conditions, false, backend));
        }
    }

    #[test]
    fn a_percentage_label_matches_what_the_slider_emits() {
        assert_eq!(percent(0.0), 0);
        assert_eq!(percent(0.155), 16);
        assert_eq!(percent(1.0), 100);
        // Out-of-range readings cannot move a slider off its track.
        assert_eq!(percent(4.0), 100);
        assert_eq!(percent(-1.0), 0);
    }
}
