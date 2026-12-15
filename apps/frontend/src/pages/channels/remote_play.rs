//! PlayStation Remote Play setup on the Channels page: find PS4/PS5
//! consoles on the network and pair StreamIt with one.
//!
//! Pairing needs the console's on-screen PIN and the PSN account id of the
//! user signed in on it. The account id comes from "Sign in with
//! PlayStation" (`crate::psn_signin`), or is typed in for a console that
//! never signs in to PSN (a jailbroken one with an offline-activated
//! account). Each pairing is saved in the user's own config folder,
//! `StreamIt/ps-remote-play/<console id>.json`; nothing about a console is
//! kept anywhere else.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::time::Duration;

use dioxus::prelude::*;
use ps_remote_play::constants::InteropConstants;
use ps_remote_play::discovery::{discover_all, ConsoleFamily, ConsoleState, DiscoveryReply};
use ps_remote_play::pairing::{pair_with_pin, PairError, PairingRecord};
use ps_remote_play::session::CONTROL_PORT;
use serde::{Deserialize, Serialize};

/// A paired console, as saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairedConsole {
    /// The console's id (its `host-id`), the stable key.
    pub host_id: String,
    pub name: String,
    pub record: PairingRecord,
}

fn pairing_dir() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("StreamIt").join("ps-remote-play"))
}

/// A file name safe for any `host-id` the network might send.
fn file_name(host_id: &str) -> String {
    let safe: String = host_id.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!("console-{safe}.json")
}

pub fn load_paired() -> Vec<PairedConsole> {
    let Some(dir) = pairing_dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("console-"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|text| serde_json::from_str(&text).ok())
        .collect()
}

fn save_paired(console: &PairedConsole) -> Result<(), String> {
    let dir = pairing_dir().ok_or("couldn't find a per-user config folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(console).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(file_name(&console.host_id)), text).map_err(|e| e.to_string())
}

/// This PC's address on the route to `console` (no packet is sent).
fn local_address_towards(console: IpAddr) -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect((console, CONTROL_PORT)).ok()?;
    Some(socket.local_addr().ok()?.ip().to_string())
}

/// Every PS5 and PS4 that answers on any network this PC is on.
fn find_consoles() -> Vec<(SocketAddr, DiscoveryReply)> {
    let mut found = Vec::new();
    for family in [ConsoleFamily::Ps5, ConsoleFamily::Ps4] {
        if let Ok(replies) = discover_all(family, Duration::from_secs(2)) {
            found.extend(replies);
        }
    }
    found
}

fn pair_error_text(err: &PairError) -> String {
    match err {
        PairError::WrongPinOrAccount => {
            "The console didn't accept that. Check the PIN (it changes each time the Pair Device screen opens) \
             and that the account is the one signed in on the console."
                .into()
        }
        PairError::Refused { status, reason } => match reason {
            Some(code) => format!("The console refused pairing ({status}, code {code})."),
            None => format!("The console refused pairing ({status})."),
        },
        PairError::BadParams => "Enter an account and the PIN.".into(),
        PairError::Malformed => "The console's reply wasn't understood.".into(),
        PairError::Io(e) => format!("Couldn't reach the console: {e}"),
    }
}

#[component]
pub fn RemotePlaySettings() -> Element {
    let constants = use_hook(InteropConstants::bundled);
    let can_sign_in = constants.psn_oauth.is_some();
    let mut consoles = use_signal(Vec::<(SocketAddr, DiscoveryReply)>::new);
    let mut searching = use_signal(|| false);
    let mut searched = use_signal(|| false);
    let mut paired = use_signal(load_paired);
    let mut pairing_with = use_signal(|| None::<String>);

    let search = move |_| {
        searching.set(true);
        spawn(async move {
            let found = tokio::task::spawn_blocking(find_consoles).await.unwrap_or_default();
            consoles.set(found);
            searching.set(false);
            searched.set(true);
        });
    };

    rsx! {
        section { class: "core-settings-group",
            h2 { class: "core-settings-group-title", "PlayStation Remote Play" }
            p { class: "core-option-info",
                "Play your own PS5 or PS4 through StreamIt. Pair once per console: on the console open \
                 Settings › System › Remote Play › Pair Device to see its PIN."
            }
            div { class: "core-folder-row",
                button {
                    r#type: "button",
                    class: "core-store-button primary",
                    disabled: *searching.read(),
                    onclick: search,
                    if *searching.read() { "Searching…" } else { "Find consoles" }
                }
            }
            if *searched.read() && consoles.read().is_empty() {
                p { class: "core-option-info warn",
                    "No PlayStation answered. Make sure it's on (or in rest mode with \"Stay connected to the \
                     internet\" on) and on the same network as this PC."
                }
            }
            for (addr, reply) in consoles.read().iter().cloned() {
                {
                    let is_paired = paired.read().iter().any(|p| p.host_id == reply.host_id);
                    let state = match reply.state {
                        ConsoleState::Awake => "On",
                        ConsoleState::Standby => "Rest mode",
                        ConsoleState::Other(_) => "Unknown state",
                    };
                    let id = reply.host_id.clone();
                    let open = pairing_with.read().as_deref() == Some(id.as_str());
                    rsx! {
                        div { key: "{reply.host_id}", class: "core-option core-option-stacked",
                            div { class: "core-option-text",
                                span { class: "core-option-label", "{reply.host_name} ({reply.host_type})" }
                                span { class: "core-option-info",
                                    "{state} · {addr.ip()}"
                                    if is_paired { " · Paired" }
                                }
                            }
                            if !open {
                                button {
                                    r#type: "button",
                                    class: "core-store-button",
                                    onclick: move |_| pairing_with.set(Some(id.clone())),
                                    if is_paired { "Pair again" } else { "Pair" }
                                }
                            } else {
                                PairForm {
                                    console: addr.ip(),
                                    reply: reply.clone(),
                                    can_sign_in,
                                    on_done: move |result: Option<PairedConsole>| {
                                        if let Some(console) = result {
                                            let mut list = paired.write();
                                            list.retain(|p| p.host_id != console.host_id);
                                            list.push(console);
                                        }
                                        pairing_with.set(None);
                                    },
                                }
                            }
                        }
                    }
                }
            }
            if !paired.read().is_empty() {
                h3 { class: "core-settings-group-title", "Paired consoles" }
                for console in paired.read().iter() {
                    p { key: "{console.host_id}", class: "core-option-info", "{console.name}" }
                }
            }
        }
    }
}

/// Account, PIN and the Pair button for one console.
#[component]
fn PairForm(console: IpAddr, reply: DiscoveryReply, can_sign_in: bool, on_done: EventHandler<Option<PairedConsole>>) -> Element {
    let mut account_id = use_signal(String::new);
    let mut signed_in_as = use_signal(|| None::<String>);
    let mut pin = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut message = use_signal(|| None::<Result<String, String>>);
    let family = reply.family().unwrap_or(ConsoleFamily::Ps5);

    let sign_in = move |_| {
        busy.set(true);
        message.set(None);
        spawn(async move {
            let result = tokio::task::spawn_blocking(|| {
                let constants = InteropConstants::bundled();
                let client = constants.psn_oauth.ok_or_else(|| "Sign-in isn't available in this build.".to_string())?;
                crate::psn_signin::sign_in(&client).map_err(|e| match e {
                    crate::psn_signin::SignInError::Cancelled => "Sign-in was cancelled.".to_string(),
                    other => format!("Sign-in failed: {other:?}"),
                })
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            match result {
                Ok(account) => {
                    account_id.set(account.account_id);
                    signed_in_as.set(Some(account.online_id));
                }
                Err(e) => message.set(Some(Err(e))),
            }
            busy.set(false);
        });
    };

    let pair = {
        let reply = reply.clone();
        move |_| {
            let account = account_id.read().trim().to_string();
            let pin_text = pin.read().trim().to_string();
            let Ok(pin_value) = pin_text.parse::<u32>() else {
                message.set(Some(Err("The PIN is the 8 digits the console shows.".into())));
                return;
            };
            if account.is_empty() {
                message.set(Some(Err("Sign in, or enter the PSN account id.".into())));
                return;
            }
            busy.set(true);
            message.set(None);
            let reply = reply.clone();
            spawn(async move {
                let result = tokio::task::spawn_blocking(move || {
                    let client_ip = local_address_towards(console).ok_or_else(|| "No route to the console.".to_string())?;
                    let constants = InteropConstants::bundled();
                    let record = pair_with_pin(
                        SocketAddr::new(console, CONTROL_PORT),
                        family,
                        pin_value,
                        &account,
                        &client_ip,
                        &constants,
                        Duration::from_secs(10),
                    )
                    .map_err(|e| pair_error_text(&e))?;
                    let paired = PairedConsole { host_id: reply.host_id.clone(), name: reply.host_name.clone(), record };
                    save_paired(&paired)?;
                    Ok::<_, String>(paired)
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
                busy.set(false);
                match result {
                    Ok(paired) => on_done.call(Some(paired)),
                    Err(e) => message.set(Some(Err(e))),
                }
            });
        }
    };

    rsx! {
        div { class: "remote-play-pair",
            if can_sign_in {
                div { class: "core-folder-row",
                    button {
                        r#type: "button",
                        class: "core-store-button",
                        disabled: *busy.read(),
                        onclick: sign_in,
                        "Sign in with PlayStation"
                    }
                    if let Some(name) = signed_in_as.read().as_ref() {
                        span { class: "core-option-info", "Signed in as {name}" }
                    }
                }
            }
            div { class: "core-folder-row",
                input {
                    r#type: "text",
                    class: "core-folder-input",
                    "aria-label": "PSN account id",
                    placeholder: if can_sign_in { "Or type the PSN account id" } else { "PSN account id" },
                    value: "{account_id}",
                    oninput: move |e| account_id.set(e.value()),
                }
            }
            div { class: "core-folder-row",
                input {
                    r#type: "text",
                    class: "core-folder-input",
                    "aria-label": "PIN",
                    inputmode: "numeric",
                    maxlength: "8",
                    placeholder: "8-digit PIN from the console",
                    value: "{pin}",
                    oninput: move |e| pin.set(e.value()),
                }
                button {
                    r#type: "button",
                    class: "core-store-button primary",
                    disabled: *busy.read(),
                    onclick: pair,
                    if *busy.read() { "Working…" } else { "Pair" }
                }
                button {
                    r#type: "button",
                    class: "core-store-button",
                    onclick: move |_| on_done.call(None),
                    "Cancel"
                }
            }
            if let Some(Err(text)) = message.read().as_ref() {
                p { class: "error", role: "alert", "{text}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_ids_make_safe_file_names() {
        assert_eq!(file_name("0123456789AB"), "console-0123456789AB.json");
        assert_eq!(file_name("../../evil"), "console-evil.json");
    }

    #[test]
    fn pair_errors_read_as_instructions() {
        assert!(pair_error_text(&PairError::WrongPinOrAccount).contains("PIN"));
        assert!(pair_error_text(&PairError::Refused { status: 403, reason: Some("80108b09".into()) }).contains("80108b09"));
    }
}
