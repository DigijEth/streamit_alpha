use sea_orm::entity::prelude::*;

/// One row per client install that has ever connected ("Connected devices").
/// No `user_id` column on purpose: a device is a property of the *server*,
/// not of an account — the same physical TV client can be used by several
/// profiles, and revoking it has to cut off all of them at once.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "devices")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    /// Client-generated, stable for the life of that install. Unique — it is
    /// the key the client presents on every connection; `id` is the
    /// server-side handle admin URLs use instead, so no admin route ever
    /// depends on a client-chosen string.
    #[sea_orm(unique)]
    pub device_id: String,
    pub display_name: String,
    /// Free-form device class, e.g. `"desktop"`, `"tv"`, `"phone"`. Not
    /// CHECK-constrained: new client form factors must not require a
    /// migration before they can register.
    pub device_type: String,
    /// OS/platform string, e.g. `"windows"`, `"linux"`, `"android"`.
    pub platform: String,
    /// Hex-encoded fingerprint of the client's pinned TLS certificate.
    /// `None` until the device has actually pinned one (a plain-HTTP LAN
    /// client never will).
    pub cert_fingerprint: Option<String>,
    pub first_seen: TimeDateTimeWithTimeZone,
    pub last_seen: TimeDateTimeWithTimeZone,
    pub last_seen_ip: Option<String>,
    /// Admin kill switch. A revoked device keeps its row (so the admin list
    /// still shows it, and so a re-registration is recognised as the *same*
    /// device rather than silently readmitted as a new one) but must be
    /// refused by the transport layer.
    pub revoked: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
