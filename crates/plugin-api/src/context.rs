//! [`PluginContext`] — passed to [`crate::ServerPlugin::on_startup`] so a
//! plugin can spawn background jobs (Twitch polling, SM auto-scheduler
//! runs — see CHANNELNOW_DESIGN.md's "SM — the auto-scheduler" and "What
//! ChannelNow adds on top of core YouTube/Twitch") without reaching into
//! `server` internals.

use sea_orm::DatabaseConnection;

/// Placeholder handle for periodic background task scheduling.
///
/// CHANNELNOW_DESIGN.md's `PluginContext.jobs` field is typed `JobScheduler`
/// with the comment "handle for periodic background tasks (Twitch polling,
/// SM runs)" but no such type exists anywhere in the workspace yet — there
/// is no dedicated jobs crate, and `server` (which would own the real
/// scheduler) is itself still an empty stub at this point in the build.
///
/// TODO(integration): replace this with the real scheduler handle (likely
/// backed by `tokio` tasks plus a cron-style crate, owned by `server`) once
/// that lands, and give plugins an actual way to register periodic work
/// through it.
#[derive(Clone, Default)]
pub struct JobScheduler {
    _private: (),
}

/// Everything a [`crate::ServerPlugin`] needs at startup: a database handle,
/// an HTTP client for outbound calls (Twitch/YouTube API polling), and a
/// handle for scheduling its own periodic background work. Shape matches
/// CHANNELNOW_DESIGN.md's "Plugin architecture" section exactly, except
/// `jobs` is the [`JobScheduler`] placeholder above pending a real
/// implementation.
pub struct PluginContext {
    pub db: DatabaseConnection,
    pub http: reqwest::Client,
    pub jobs: JobScheduler,
}
