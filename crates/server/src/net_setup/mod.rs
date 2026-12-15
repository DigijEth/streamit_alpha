//! Listener plumbing: TLS (`tls` submodule), the plain-HTTP-to-HTTPS
//! redirect on the same port (`https_redirect`), and best-effort
//! UPnP/NAT-PMP port mapping (`upnp` submodule).
//!
//! The server serves HTTPS in both modes. [`config::ServerMode::Local`] (the
//! default) is LAN-only; [`config::ServerMode::External`] additionally asks
//! the gateway for a port mapping and is only honoured when an admin account
//! has a password. TLS is not what separates the two — every listener uses
//! it.
//!
//! Explicitly out of scope here (deferred to when a general relay service
//! exists per `docs/WATCHPARTY_DESIGN.md`): any relay/NAT-traversal
//! fallback for when direct connectivity *and* UPnP both fail. This module
//! only ever attempts direct reachability (TLS termination + a port-map
//! request) and logs a warning on failure — it never blocks startup and
//! never talks to a relay. `config.server.public_hostname` is stored/
//! exposed for a relay layer to read later, but nothing here resolves or
//! verifies it.

pub mod http3;
pub mod https_redirect;
pub mod tls;
pub mod upnp;
