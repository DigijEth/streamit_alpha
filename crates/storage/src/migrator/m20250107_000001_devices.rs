//! Adds `devices` — one row per client install that has ever talked to this
//! server ("Connected devices" in the admin UI).
//!
//! Why a real table rather than another `app_settings` blob: unlike the
//! `streaming.*`/`server.*` settings, this is an unbounded, queried-by-key
//! collection — the TLS transport looks a device up by its pinned
//! certificate fingerprint on *every* connection, and the admin UI lists and
//! revokes them individually. A JSON blob in `app_settings` would turn both
//! into a full read-modify-write of one row, which is exactly the
//! lost-update hazard `app_settings` is unsuited for.
//!
//! `device_id` (client-generated, stable across reinstalls of the same
//! profile) is the natural key the client presents; `id` stays a server-side
//! UUID so admin URLs (`DELETE /admin/devices/{id}`) never leak or depend on
//! a client-chosen string. Both are unique, hence the UNIQUE on `device_id`
//! rather than a plain index.
//!
//! `cert_fingerprint` is a hex string, not bytes: it is compared for exact
//! equality and displayed verbatim in the pairing UI (so a user can read it
//! off both ends), never arithmetic'd over. Nullable because a device row
//! can exist before pinning has happened (e.g. a plain-HTTP LAN client).

use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(name("devices"))
                    .if_not_exists()
                    .col(pk_uuid(name("id")))
                    .col(string_uniq(name("device_id")))
                    .col(string(name("display_name")))
                    .col(string(name("device_type")))
                    .col(string(name("platform")))
                    .col(string_null(name("cert_fingerprint")))
                    .col(timestamp_with_time_zone(name("first_seen")))
                    .col(timestamp_with_time_zone(name("last_seen")))
                    .col(string_null(name("last_seen_ip")))
                    .col(boolean(name("revoked")))
                    .to_owned(),
            )
            .await?;

        // Plain (non-unique) indexes must go through `create_index`, never
        // chained onto `Table::create()` — see
        // `m20250102_000001_playback_sessions`'s comment for the invalid-DDL
        // reason.
        //
        // Fingerprint lookup is on the hot path of every TLS handshake the
        // transport layer pins, so it gets its own index. It is deliberately
        // *not* UNIQUE: a device that regenerates its keypair transiently
        // leaves the old fingerprint behind on another (revoked) row, and a
        // UNIQUE constraint would turn that ordinary case into a hard insert
        // failure.
        manager
            .create_index(
                Index::create()
                    .name("ix-devices-cert_fingerprint")
                    .table(name("devices"))
                    .col(name("cert_fingerprint"))
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("ix-devices-last_seen")
                    .table(name("devices"))
                    .col(name("last_seen"))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(name("devices")).if_exists().to_owned())
            .await
    }
}
