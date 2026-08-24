//! Startup plumbing for [`config::ServerMode::External`] — TLS
//! (`tls` submodule) and best-effort UPnP/NAT-PMP port mapping (`upnp`
//! submodule).
//!
//! Nothing in [`config::ServerMode::Local`] (the default) touches this
//! module at all — `main.rs` only calls into it when
//! `config.server.mode == ServerMode::External`, so local-mode startup is
//! byte-for-byte the same plain-HTTP path as before this module existed.
//!
//! Explicitly out of scope here (deferred to when a general relay service
//! exists per `docs/WATCHPARTY_DESIGN.md`): any relay/NAT-traversal
//! fallback for when direct connectivity *and* UPnP both fail. This module
//! only ever attempts direct reachability (TLS termination + a port-map
//! request) and logs a warning on failure — it never blocks startup and
//! never talks to a relay. `config.server.public_hostname` is stored/
//! exposed for a relay layer to read later, but nothing here resolves or
//! verifies it.

pub mod tls;
pub mod upnp;
