use sea_orm::entity::prelude::*;

/// One row per playback session (`POST /playback/sessions` in
/// PHASE1_DESIGN.md's HTTP API surface). Tracks the direct-play-vs-transcode
/// decision made for the session and its liveness (`last_heartbeat_at`) so a
/// crashed/abandoned client's session can be reaped. The "incognito" flag
/// only ever gates `watch_state` writes (see `WatchStateRepository`) — the
/// session row itself is always created/tracked normally, incognito or not.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "playback_sessions")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid,
    pub media_item_id: Uuid,
    pub media_file_id: Uuid,
    /// CHECK (decision IN ('direct_play','transcode')).
    pub decision: String,
    /// The `transcode::TranscodeProfile::name` in use, when `decision =
    /// 'transcode'`; `None` for direct play.
    pub transcode_profile_name: Option<String>,
    pub incognito: bool,
    /// CHECK (status IN ('active','stopped')).
    pub status: String,
    pub position_ms: i64,
    pub started_at: TimeDateTimeWithTimeZone,
    pub last_heartbeat_at: TimeDateTimeWithTimeZone,
    pub stopped_at: Option<TimeDateTimeWithTimeZone>,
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
    #[sea_orm(
        belongs_to = "super::media_files::Entity",
        from = "Column::MediaFileId",
        to = "super::media_files::Column::Id",
        on_delete = "Cascade"
    )]
    MediaFile,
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

impl Related<super::media_files::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MediaFile.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
