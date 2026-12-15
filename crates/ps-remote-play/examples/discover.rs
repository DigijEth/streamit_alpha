//! Lists the PlayStation consoles on this network.
//!
//! `cargo run -p ps-remote-play --example discover`
//!
//! Broadcasts the discovery message for PS5 (UDP 9302) and PS4 (UDP 987) and
//! prints every console that answers, with whether it is awake or in rest
//! mode. Sends nothing else: it does not wake, pair with or connect to
//! anything.

use std::time::Duration;

use ps_remote_play::discovery::{discover, ConsoleFamily};

fn main() {
    let mut any = false;
    for family in [ConsoleFamily::Ps5, ConsoleFamily::Ps4] {
        match discover(family, Duration::from_secs(3)) {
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
