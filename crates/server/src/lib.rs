//! Library surface for the `server` binary crate.
//!
//! Split out so the real, production route wiring (`routes::build_router`)
//! and its supporting modules (`auth`, `convert`, `error`) can be reused
//! by `crates/integration-tests` to spin up the actual StreamIt HTTP API
//! against a throwaway database, instead of that crate re-guessing route
//! paths / DTO shapes / auth wiring. `main.rs` is a thin binary shell on
//! top of this crate.

pub mod auth;
pub mod convert;
pub mod device_context;
pub mod error;
pub mod mdns;
pub mod net_setup;
pub mod pairing;
pub mod plugin_seed;
pub mod routes;

#[cfg(test)]
mod test_support;
