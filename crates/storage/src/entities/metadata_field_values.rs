use sea_orm::entity::prelude::*;

/// One row per (item, field). Makes per-field mix-and-match-across-providers
/// and per-field locking possible.
/// UNIQUE (media_item_id, field_name) is enforced in the migration DDL.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "metadata_field_values")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub field_name: String,
    pub value: Json,
    /// CHECK (origin IN ('provider','manual')).
    pub origin: String,
    /// FK -> metadata_sources.key, set when origin = 'provider'.
    pub source_key: Option<String>,
    pub provider_match_id: Option<Uuid>,
    pub locked: bool,
    pub updated_by: Option<Uuid>,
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
    #[sea_orm(
        belongs_to = "super::provider_matches::Entity",
        from = "Column::ProviderMatchId",
        to = "super::provider_matches::Column::Id",
        on_delete = "SetNull"
    )]
    ProviderMatch,
    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::UpdatedBy",
        to = "super::users::Column::Id",
        on_delete = "SetNull"
    )]
    UpdatedByUser,
}

impl Related<super::media_items::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MediaItem.def()
    }
}

impl Related<super::provider_matches::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ProviderMatch.def()
    }
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::UpdatedByUser.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
