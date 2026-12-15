//! Step 2 — trust the server's certificate (TOFU).
//!
//! The security model is `streamit-secure-transport`'s: the server signs its
//! own certificate, the client remembers the first one it sees, and every
//! later connection must present the same one. There is no CA to ask, so the
//! *only* moment an impersonator could slip in is this first contact — which
//! is exactly why this step exists as a visible step rather than something
//! that happens silently behind the wizard.
//!
//! **Two deliberately unequal presentations.** A first pin is reassurance:
//! the fingerprint is shown, comparing it against the one the server printed
//! at startup is offered as something a cautious user *may* do, and the
//! Continue button is right there. A *changed* fingerprint is an alarm: it
//! is the one outcome with no Continue button at all, because the honest
//! explanations ("you reinstalled your server" and "someone is impersonating
//! it") are indistinguishable from here and only the user knows which
//! happened. Re-pinning is possible, but it takes a separate, explicit
//! confirmation — never a single click, and never a default.

use dioxus::prelude::*;

use crate::trust::{self, TrustOutcome};

#[component]
pub fn TrustStep(
    base_url: String,
    display_name: Option<String>,
    on_trusted: EventHandler<()>,
    on_back: EventHandler<()>,
) -> Element {
    let mut repin_confirmed = use_signal(|| false);
    let mut repin_error = use_signal(|| None::<String>);

    let mut outcome = use_resource({
        let base_url = base_url.clone();
        move || {
            let base_url = base_url.clone();
            async move { trust::probe(&base_url).await }
        }
    });

    let server_label = display_name.clone().unwrap_or_else(|| base_url.clone());
    let current = outcome.read().clone();

    rsx! {
        div { class: "fr-step",
            h2 { "Trust this server" }
            p { class: "fr-step-lead", "Making sure " strong { "{server_label}" } " is really your server." }

            {match current {
                None => rsx! {
                    p { class: "fr-searching", "Checking this server's identity…" }
                },

                Some(TrustOutcome::NotEncrypted) => rsx! {
                    div { class: "fr-trust-card fr-trust-plain",
                        h3 { "This connection isn't encrypted" }
                        p {
                            "This address uses plain HTTP, so there is no certificate to \
                             check and nothing for StreamIt to remember. Current StreamIt \
                             servers always use HTTPS: go back and enter the address with \
                             https:// instead. Only an older server needs http://."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "cs-button cs-button-primary",
                        onclick: move |_| on_trusted.call(()),
                        "Continue"
                    }
                },

                Some(TrustOutcome::NewlyPinned { fingerprint }) => rsx! {
                    div { class: "fr-trust-card fr-trust-ok",
                        h3 { "Remembered this server" }
                        p {
                            "StreamIt will only ever connect to a server presenting this exact \
                             certificate from now on, and will warn you loudly if that changes."
                        }
                        code { class: "fr-fingerprint", "{fingerprint}" }
                        details { class: "fr-verify",
                            summary { "Want to double-check? (optional)" }
                            p {
                                "Your server prints the same fingerprint in its log when it \
                                 starts, and shows it on the admin overview page. If the two \
                                 match, nothing was intercepted. Worth doing once if you're on \
                                 a network you don't control — otherwise you can skip it."
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "cs-button cs-button-primary",
                        onclick: move |_| on_trusted.call(()),
                        "Continue"
                    }
                },

                Some(TrustOutcome::AlreadyTrusted { fingerprint }) => rsx! {
                    div { class: "fr-trust-card fr-trust-ok",
                        h3 { "Certificate matches" }
                        p { "You've connected to this server before and its identity is unchanged." }
                        code { class: "fr-fingerprint", "{fingerprint}" }
                    }
                    button {
                        r#type: "button",
                        class: "cs-button cs-button-primary",
                        onclick: move |_| on_trusted.call(()),
                        "Continue"
                    }
                },

                Some(TrustOutcome::Mismatch { pinned, presented }) => rsx! {
                    div { class: "fr-trust-card fr-trust-danger", role: "alert",
                        h3 { "\u{26A0} This server's identity has changed" }
                        p { class: "fr-danger-lead",
                            "The server at this address is presenting a different certificate \
                             than the one StreamIt remembered. Nothing has been sent to it."
                        }
                        p {
                            "There are two explanations, and StreamIt cannot tell them apart:"
                        }
                        ul { class: "fr-danger-reasons",
                            li {
                                strong { "You reinstalled or reset your server." }
                                " A fresh install generates a brand new certificate. This is \
                                 the common, harmless case — but only you can confirm it."
                            }
                            li {
                                strong { "Something is impersonating your server." }
                                " On a network you don't control, this is what an attempt to \
                                 intercept your library and your password looks like."
                            }
                        }
                        dl { class: "fr-fingerprint-compare",
                            div {
                                dt { "Expected (remembered)" }
                                dd { code { class: "fr-fingerprint", "{pinned}" } }
                            }
                            div {
                                dt { "Presented now" }
                                dd { code { class: "fr-fingerprint fr-fingerprint-bad", "{presented}" } }
                            }
                        }

                        if let Some(msg) = repin_error.read().as_ref() {
                            div { class: "form-error", role: "alert", "{msg}" }
                        }

                        div { class: "fr-danger-actions",
                            button {
                                r#type: "button",
                                class: "cs-button cs-button-primary",
                                onclick: move |_| on_back.call(()),
                                "Go back — don't connect"
                            }
                            label { class: "fr-repin-confirm",
                                input {
                                    r#type: "checkbox",
                                    checked: *repin_confirmed.read(),
                                    onchange: move |evt| repin_confirmed.set(evt.checked()),
                                }
                                span {
                                    "I reinstalled this server myself, and I've checked that the \
                                     fingerprint above matches the one it prints."
                                }
                            }
                            button {
                                r#type: "button",
                                class: "cs-button cs-button-danger",
                                disabled: !*repin_confirmed.read(),
                                onclick: {
                                    let base_url = base_url.clone();
                                    move |_| {
                                        match trust::repin(&base_url, presented) {
                                            Ok(()) => {
                                                repin_error.set(None);
                                                repin_confirmed.set(false);
                                                // Re-probe rather than
                                                // proceeding on faith: the
                                                // next handshake either
                                                // matches the new pin or
                                                // something is still wrong,
                                                // and the user should see
                                                // which.
                                                outcome.restart();
                                            }
                                            Err(err) => repin_error.set(Some(err)),
                                        }
                                    }
                                },
                                "Trust the new certificate"
                            }
                        }
                    }
                },

                Some(TrustOutcome::Unreachable { error }) => rsx! {
                    div { class: "fr-trust-card fr-trust-plain",
                        h3 { "Couldn't reach this server" }
                        p { class: "cs-mono", "{error}" }
                        p {
                            "Check the address and that the server is running. Nothing has been \
                             trusted or remembered."
                        }
                    }
                    div { class: "fr-step-actions",
                        button {
                            r#type: "button",
                            class: "cs-button",
                            onclick: move |_| on_back.call(()),
                            "Pick a different server"
                        }
                        button {
                            r#type: "button",
                            class: "cs-button cs-button-primary",
                            onclick: move |_| outcome.restart(),
                            "Try again"
                        }
                    }
                },
            }}
        }
    }
}
