use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "libraries")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub name: String,
    /// CHECK (item_type IN ('movie','show','game')) — libraries only hold top-level kinds.
    /// ('game' widened onto the original ('movie','show') CHECK by
    /// `m20250104_000001_libraries_allow_game` — see that migration.)
    pub item_type: String,
    pub created_at: TimeDateTimeWithTimeZone,
    pub updated_at: TimeDateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::library_paths::Entity")]
    LibraryPaths,
    #[sea_orm(has_many = "super::library_provider_config::Entity")]
    LibraryProviderConfig,
    #[sea_orm(has_many = "super::media_items::Entity")]
    MediaItems,
    #[sea_orm(has_many = "super::scan_jobs::Entity")]
    ScanJobs,
}

impl Related<super::library_paths::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::LibraryPaths.def()
    }
}

impl Related<super::library_provider_config::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::LibraryProviderConfig.def()
    }
}

impl Related<super::media_items::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MediaItems.def()
    }
}

impl Related<super::scan_jobs::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ScanJobs.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
