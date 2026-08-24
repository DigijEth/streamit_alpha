use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "users")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(unique)]
    pub username: String,
    /// `None` means this account has no password set (default for a freshly
    /// created account) — `POST /auth/select-profile` issues tokens for it
    /// immediately, with no password check. `Some(hash)` means a real
    /// argon2 hash is set and only `POST /auth/login` will accept it. See
    /// `crates/server/src/auth.rs`'s doc comment for the full model.
    pub password_hash: Option<String>,
    pub is_admin: bool,
    pub created_at: TimeDateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::watch_state::Entity")]
    WatchState,
    #[sea_orm(has_many = "super::watchlist::Entity")]
    Watchlist,
    #[sea_orm(has_many = "super::user_preferences::Entity")]
    UserPreferences,
    #[sea_orm(has_many = "super::linked_accounts::Entity")]
    LinkedAccounts,
    #[sea_orm(has_many = "super::playback_sessions::Entity")]
    PlaybackSessions,
}

impl Related<super::watch_state::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::WatchState.def()
    }
}

impl Related<super::watchlist::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Watchlist.def()
    }
}

impl Related<super::user_preferences::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::UserPreferences.def()
    }
}

impl Related<super::linked_accounts::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::LinkedAccounts.def()
    }
}

impl Related<super::playback_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::PlaybackSessions.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
