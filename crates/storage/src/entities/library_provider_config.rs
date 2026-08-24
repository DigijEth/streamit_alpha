use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "library_provider_config")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub library_id: Uuid,
    /// FK -> metadata_sources.key.
    pub source_key: String,
    pub priority: i32,
    pub enabled: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::libraries::Entity",
        from = "Column::LibraryId",
        to = "super::libraries::Column::Id",
        on_delete = "Cascade"
    )]
    Library,
    #[sea_orm(
        belongs_to = "super::metadata_sources::Entity",
        from = "Column::SourceKey",
        to = "super::metadata_sources::Column::Key",
        on_delete = "Cascade"
    )]
    MetadataSource,
}

impl Related<super::libraries::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Library.def()
    }
}

impl Related<super::metadata_sources::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MetadataSource.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
