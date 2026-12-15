//! "Sign in with PlayStation", for pairing a PS4/PS5.
//!
//! Sony's sign-in page has to end on Sony's own redirect address, which a
//! normal browser can't hand back to StreamIt. So StreamIt shows the page
//! itself, in a small window run as a **separate process** of this same
//! executable (`streamit_client --psn-signin <url>`): a web view with its
//! own event loop, kept out of the main window's. When Sony redirects, the
//! window stops, prints the code on stdout and exits. The main process then
//! exchanges the code and looks up the account (`ps_remote_play::psn`).

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use ps_remote_play::constants::PsnOauthClient;
use ps_remote_play::psn::{self, PsnAccount, PsnError};

/// The command-line switch that runs the sign-in window.
pub const SWITCH: &str = "--psn-signin";

/// This install's PlayStation device id: 16 random bytes made once and kept
/// in the user's own config folder (`StreamIt/ps-remote-play/device-id`).
/// Used for sign-in and as the session's `RP-Did`.
pub fn device_id() -> Option<[u8; 16]> {
    let path = dirs::config_dir()?.join("StreamIt").join("ps-remote-play").join("device-id");
    if let Some(bytes) = std::fs::read_to_string(&path).ok().and_then(|t| decode16(t.trim())) {
        return Some(bytes);
    }
    let fresh: [u8; 16] = *uuid::Uuid::new_v4().as_bytes();
    std::fs::create_dir_all(path.parent()?).ok()?;
    std::fs::write(&path, encode(&fresh)).ok()?;
    Some(fresh)
}

fn encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode16(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// What the sign-in window reports on stdout.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WindowResult {
    Code(String),
    Cancelled,
}

fn parse_window_output(line: &str) -> WindowResult {
    match line.trim().strip_prefix("CODE ") {
        Some(code) if !code.trim().is_empty() => WindowResult::Code(code.trim().to_string()),
        _ => WindowResult::Cancelled,
    }
}

/// Why sign-in did not give an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInError {
    /// The user closed the window, or Sony reported an error.
    Cancelled,
    NoDeviceId,
    Window(String),
    Psn(PsnError),
}

/// Runs the whole sign-in: opens the window, waits for it, exchanges the
/// code and returns the signed-in account. Blocking; call off the UI thread.
pub fn sign_in(client: &PsnOauthClient) -> Result<PsnAccount, SignInError> {
    let device = psn::device_id(&device_id().ok_or(SignInError::NoDeviceId)?);
    let locale = std::env::var("LANG")
        .ok()
        .and_then(|l| l.split('.').next().map(|s| s.replace('-', "_")))
        .filter(|l| l.len() >= 2)
        .unwrap_or_else(|| "en_US".to_string());
    let url = psn::authorize_url(client, &device, &locale);

    let exe: PathBuf = std::env::current_exe().map_err(|e| SignInError::Window(e.to_string()))?;
    let mut child = Command::new(exe)
        .arg(SWITCH)
        .arg(&url)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| SignInError::Window(e.to_string()))?;
    let stdout = child.stdout.take().ok_or_else(|| SignInError::Window("no output from the window".into()))?;
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).map_err(|e| SignInError::Window(e.to_string()))?;
    let _ = child.wait();

    match parse_window_output(&line) {
        WindowResult::Cancelled => Err(SignInError::Cancelled),
        WindowResult::Code(code) => {
            let token = psn::exchange_code(client, &code, &device).map_err(SignInError::Psn)?;
            psn::account_info(&token).map_err(SignInError::Psn)
        }
    }
}

/// The sign-in window itself, run in the child process. Never returns.
pub fn run_window(url: String) -> ! {
    use dioxus::desktop::tao::dpi::LogicalSize;
    use dioxus::desktop::tao::event::{Event, WindowEvent};
    use dioxus::desktop::tao::event_loop::{ControlFlow, EventLoopBuilder};
    use dioxus::desktop::tao::window::WindowBuilder;
    use dioxus::desktop::wry::WebViewBuilder;

    let event_loop = EventLoopBuilder::<String>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let window = match WindowBuilder::new()
        .with_title("Sign in with PlayStation")
        .with_inner_size(LogicalSize::new(480.0, 720.0))
        .build(&event_loop)
    {
        Ok(window) => window,
        Err(_) => {
            println!("CANCELLED");
            std::process::exit(1);
        }
    };
    let webview = WebViewBuilder::new()
        .with_url(url)
        .with_navigation_handler(move |target| {
            if psn::is_redirect(&target) {
                // Stop here: the redirect page itself is never loaded.
                let _ = proxy.send_event(target);
                false
            } else {
                true
            }
        })
        .build(&window);
    let webview = match webview {
        Ok(webview) => webview,
        Err(_) => {
            println!("CANCELLED");
            std::process::exit(1);
        }
    };

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let _keep_alive = &webview;
        match event {
            Event::UserEvent(redirect) => {
                match psn::code_from_redirect(&redirect) {
                    Some(code) => println!("CODE {code}"),
                    None => println!("CANCELLED"),
                }
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                println!("CANCELLED");
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_output_is_read_strictly() {
        assert_eq!(parse_window_output("CODE v3.abc\n"), WindowResult::Code("v3.abc".into()));
        assert_eq!(parse_window_output("CANCELLED\n"), WindowResult::Cancelled);
        assert_eq!(parse_window_output("CODE \n"), WindowResult::Cancelled);
        assert_eq!(parse_window_output(""), WindowResult::Cancelled, "a window that died is a cancel");
    }

    #[test]
    fn device_ids_round_trip_as_hex() {
        let id = [0x0fu8; 16];
        assert_eq!(decode16(&encode(&id)), Some(id));
        assert_eq!(decode16("short"), None);
        assert_eq!(decode16(&"zz".repeat(16)), None);
    }
}
