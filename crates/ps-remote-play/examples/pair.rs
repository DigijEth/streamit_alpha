//! Pairs StreamIt with a PS5 (or PS4) on this network.
//!
//! `cargo run -p ps-remote-play --example pair -- <console ip> <PIN> <PSN account id> [ps4]`
//!
//! On the console: Settings › System › Remote Play › Pair Device shows an
//! 8-digit PIN (valid for a few minutes). The PSN account id is the numeric
//! id of the user signed in on the console. The pairing record is saved to
//! `<config dir>/StreamIt/ps-remote-play/<console ip>.json`.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::time::Duration;

use ps_remote_play::constants::InteropConstants;
use ps_remote_play::discovery::ConsoleFamily;
use ps_remote_play::pairing::pair_with_pin;
use ps_remote_play::session::CONTROL_PORT;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: pair <console ip> <8-digit PIN> <PSN account id> [ps4]");
        std::process::exit(2);
    }
    let console: IpAddr = args[0].parse().unwrap_or_else(|_| fail(&format!("not an IP address: {}", args[0])));
    let pin: u32 = args[1].trim().parse().unwrap_or_else(|_| fail("the PIN must be the 8 digits the console shows"));
    let family = if args.get(3).is_some_and(|a| a.eq_ignore_ascii_case("ps4")) { ConsoleFamily::Ps4 } else { ConsoleFamily::Ps5 };

    // This PC's address on the route to the console (no packet is sent).
    let probe = UdpSocket::bind("0.0.0.0:0").unwrap_or_else(|e| fail(&e.to_string()));
    probe.connect((console, CONTROL_PORT)).unwrap_or_else(|e| fail(&e.to_string()));
    let client_ip = probe.local_addr().unwrap_or_else(|e| fail(&e.to_string())).ip().to_string();

    let constants = InteropConstants::bundled();
    println!("Pairing with {family:?} at {console} from {client_ip}…");
    match pair_with_pin(
        SocketAddr::new(console, CONTROL_PORT),
        family,
        pin,
        &args[2],
        &client_ip,
        &constants,
        Duration::from_secs(10),
    ) {
        Ok(record) => {
            let dir = dirs_config().join("StreamIt").join("ps-remote-play");
            std::fs::create_dir_all(&dir).unwrap_or_else(|e| fail(&e.to_string()));
            let path = dir.join(format!("{console}.json"));
            std::fs::write(&path, serde_json::to_string_pretty(&record).unwrap()).unwrap_or_else(|e| fail(&e.to_string()));
            println!("Paired. Key type {}. Saved to {}", record.key_type, path.display());
        }
        Err(err) => fail(&format!("pairing failed: {err:?}")),
    }
}

fn dirs_config() -> std::path::PathBuf {
    std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1);
}
