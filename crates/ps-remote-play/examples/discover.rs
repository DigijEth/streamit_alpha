//! Lists the PlayStation consoles on this network.
//!
//! `cargo run -p ps-remote-play --example discover [target]`
//!
//! Sends the discovery message for PS5 (UDP 9302) and PS4 (UDP 987) and
//! prints every console that answers, with whether it is awake or in rest
//! mode. Sends nothing else: it does not wake, pair with or connect to
//! anything.
//!
//! Without `target` it searches every network this PC is on (each one's own
//! broadcast address, so a VPN adapter can't swallow the search). With one
//! (a console's address or a broadcast address) it asks only there.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use ps_remote_play::discovery::{discover_all, discover_at, ConsoleFamily};

fn main() {
    let target: Option<IpAddr> = std::env::args().nth(1).map(|arg| {
        arg.parse().unwrap_or_else(|_| {
            eprintln!("not an IP address: {arg}");
            std::process::exit(2);
        })
    });
    let wait = Duration::from_secs(3);
    let mut any = false;
    for family in [ConsoleFamily::Ps5, ConsoleFamily::Ps4] {
        let result = match target {
            Some(ip) => discover_at(family, SocketAddr::new(ip, family.discovery_port()), wait),
            None => discover_all(family, wait),
        };
        match result {
            Ok(found) => {
                for (addr, reply) in found {
                    any = true;
                    println!(
                        "{} {:?} at {}: name {:?}, id {}, firmware {}",
                        reply.host_type,
                        reply.state,
                        addr.ip(),
                        reply.host_name,
                        reply.host_id,
                        reply.system_version
                    );
                }
            }
            Err(err) => eprintln!("{family:?} discovery failed: {err}"),
        }
    }
    if !any {
        println!("No PlayStation answered. Check the console is on (or in rest mode with");
        println!("\"Stay connected to the internet\" enabled) and on the same network.");
    }
}
