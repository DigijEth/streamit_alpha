use sea_orm::entity::prelude::*;

/// Polymorphic base row for movie/show/season/episode. `parent_id` is a
/// self-FK: episodes -> seasons -> shows; movies/shows have no parent.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "media_items")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub library_id: Uuid,
    /// CHECK (item_type IN ('movie','show','season','episode')).
    pub item_type: String,
    pub parent_id: Option<Uuid>,

    pub index_number: Option<i32>,
    pub parent_index_number: Option<i32>,

    // Denormalized display fields, kept in sync from metadata_field_values.
    pub title: String,
    pub sort_title: Option<String>,
    pub overview: Option<String>,
    pub year: Option<i32>,
    pub runtime_minutes: Option<i32>,
    pub primary_poster_path: Option<String>,
    pub primary_backdrop_path: Option<String>,

    /// CHECK (match_status IN ('unmatched','needs_review','matched')).
    pub match_status: String,
    pub match_confidence: Option<f64>,
    pub locked: bool,
    pub is_missing: bool,

    pub created_at: TimeDateTimeWithTimeZone,
    pub updated_at: TimeDateTimeWithTimeZone,
}

/// Self-referential FK (`parent_id -> id`), written by hand since
/// `DeriveRelation` can't express a self-join in a single derive.
#[derive(Copy, Clone, Debug, EnumIter)]
pub enum Relation {
    ParentItem,
    Library,
    MediaFiles,
    ProviderMatches,
    MetadataFieldValues,
    MetadataFieldHistory,
    Artwork,
    Subtitles,
    SkipSegments,
    ScanJobItems,
    PlaybackSessions,
}

impl RelationTrait for Relation {
    fn def(&self) -> RelationDef {
        match self {
            Self::ParentItem => Entity::belongs_to(Entity)
                .from(Column::ParentId)
                .to(Column::Id)
                .into(),
            Self::Library => Entity::belongs_to(super::libraries::Entity)
                .from(Column::LibraryId)
                .to(super::libraries::Column::Id)
                .on_delete(ForeignKeyAction::Cascade)
                .into(),
            Self::MediaFiles => Entity::has_many(super::media_files::Entity).into(),
            Self::ProviderMatches => Entity::has_many(super::provider_matches::Entity).into(),
            Self::MetadataFieldValues => {
                Entity::has_many(super::metadata_field_values::Entity).into()
            }
            Self::MetadataFieldHistory => {
                Entity::has_many(super::metadata_field_history::Entity).into()
            }
            Self::Artwork => Entity::has_many(super::artwork::Entity).into(),
            Self::Subtitles => Entity::has_many(super::subtitles::Entity).into(),
            Self::SkipSegments => Entity::has_many(super::skip_segments::Entity).into(),
            Self::ScanJobItems => Entity::has_many(super::scan_job_items::Entity).into(),
            Self::PlaybackSessions => Entity::has_many(super::playback_sessions::Entity).into(),
        }
    }
}

impl Related<super::libraries::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Library.def()
    }
}

impl Related<super::media_files::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MediaFiles.def()
    }
}

impl Related<super::provider_matches::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ProviderMatches.def()
    }
}

impl Related<super::metadata_field_values::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MetadataFieldValues.def()
    }
}

impl Related<super::metadata_field_history::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MetadataFieldHistory.def()
    }
}

impl Related<super::artwork::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Artwork.def()
    }
}

impl Related<super::subtitles::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Subtitles.def()
    }
}

impl Related<super::skip_segments::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::SkipSegments.def()
    }
}

impl Related<super::scan_job_items::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ScanJobItems.def()
    }
}

impl Related<super::playback_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::PlaybackSessions.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
