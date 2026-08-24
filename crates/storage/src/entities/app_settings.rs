use sea_orm::entity::prelude::*;

/// Generic global key/value application-settings store. `value` is
/// JSON-encoded but stored as plain TEXT (not a `json`/`jsonb` column, unlike
/// `user_preferences`) — callers own the encoding, this table is just a
/// generic string store, e.g. for provider API keys under
/// `"provider.<name>.<field>"` keys (PHASE1_DESIGN.md's `/api/v1/admin`
/// "provider config/API keys" surface). Global, not per-user — no `user_id`
/// column, unlike `user_preferences`. Adding a new setting later never needs
/// a migration.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "app_settings")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub key: String,
    /// JSON-encoded value.
    pub value: String,
    /// RFC 3339 timestamp string — plain TEXT, not `TimeDateTimeWithTimeZone`,
    /// to match the table's deliberately simple TEXT/TEXT/TEXT schema.
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
