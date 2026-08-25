use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "media_files")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub path: String,
    pub is_primary: bool,

    pub container: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub bitrate_bps: Option<i64>,
    pub duration_ms: Option<i64>,
    pub size_bytes: Option<i64>,

    /// CHECK (stereo_format IN ('sbs','hsbs')) OR NULL. `NULL` means "not
    /// (detected as) 3D" — best-effort auto-detected from the release
    /// filename at scan time by `media_scanner::filename::detect_stereo_format`.
    pub stereo_format: Option<String>,

    pub file_modified_at: Option<TimeDateTimeWithTimeZone>,
    pub created_at: TimeDateTimeWithTimeZone,
    pub updated_at: TimeDateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::media_items::Entity",
        from = "Column::MediaItemId",
        to = "super::media_items::Column::Id",
        on_delete = "Cascade"
    )]
    MediaItem,
    #[sea_orm(has_many = "super::subtitles::Entity")]
    Subtitles,
    #[sea_orm(has_many = "super::trickplay_sprites::Entity")]
    TrickplaySprites,
    #[sea_orm(has_many = "super::playback_sessions::Entity")]
    PlaybackSessions,
    /// 1:1, not 1:many — `rom_files.media_file_id` is that table's primary
    /// key. Declared `has_one` so a join through it cannot silently fan out.
    #[sea_orm(has_one = "super::rom_files::Entity")]
    RomFile,
}

impl Related<super::media_items::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MediaItem.def()
    }
}

impl Related<super::subtitles::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Subtitles.def()
    }
}

impl Related<super::trickplay_sprites::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::TrickplaySprites.def()
    }
}

impl Related<super::playback_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::PlaybackSessions.def()
    }
}

impl Related<super::rom_files::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::RomFile.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
