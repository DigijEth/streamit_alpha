//! Lists the PlayStation consoles on this network.
//!
//! `cargo run -p ps-remote-play --example discover [target]`
//!
//! Sends the discovery message for PS5 (UDP 9302) and PS4 (UDP 987) and
//! prints every console that answers, with whether it is awake or in rest
//! mode. Sends nothing else: it does not wake, pair with or connect to
//! anything.
//!
//! `target` is where to send it: a console's address, or a network's own
//! broadcast address such as `192.168.1.255`. Without one it uses
//! `255.255.255.255`, which on a PC with a VPN or virtual adapters can leave
//! through the wrong adapter and reach nothing.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use ps_remote_play::discovery::{discover_at, ConsoleFamily};

fn main() {
    let target: IpAddr = match std::env::args().nth(1) {
        Some(arg) => match arg.parse() {
            Ok(ip) => ip,
            Err(_) => {
                eprintln!("not an IP address: {arg}");
                std::process::exit(2);
            }
        },
        None => IpAddr::V4(Ipv4Addr::BROADCAST),
    };
    let mut any = false;
    for family in [ConsoleFamily::Ps5, ConsoleFamily::Ps4] {
        let to = SocketAddr::new(target, family.discovery_port());
        match discover_at(family, to, Duration::from_secs(3)) {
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
            Err(err) => eprintln!("{family:?} discovery via {to} failed: {err}"),
        }
    }
    if !any {
        println!("No PlayStation answered at {target}. Check the console is on (or in rest");
        println!("mode with \"Stay connected to the internet\" enabled) and on the same network.");
    }
}
