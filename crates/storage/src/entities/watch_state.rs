use sea_orm::entity::prelude::*;

/// One row per (user, media_item). No row is ever written for an incognito
/// playback session.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "watch_state")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub user_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    pub media_item_id: Uuid,
    pub playback_position_ms: i64,
    pub watched: bool,
    pub watched_at: Option<TimeDateTimeWithTimeZone>,
    pub last_played_at: Option<TimeDateTimeWithTimeZone>,
    /// Incremented each time playback crosses the completion threshold from
    /// a fresh/rewatch state — powers the rewatch counter.
    pub completed_count: i32,
    /// CHECK (status IN ('in_progress','completed','abandoned')).
    pub status: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::UserId",
        to = "super::users::Column::Id",
        on_delete = "Cascade"
    )]
    User,
    #[sea_orm(
        belongs_to = "super::media_items::Entity",
        from = "Column::MediaItemId",
        to = "super::media_items::Column::Id",
        on_delete = "Cascade"
    )]
    MediaItem,
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl Related<super::media_items::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MediaItem.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
