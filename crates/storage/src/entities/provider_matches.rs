use sea_orm::entity::prelude::*;

/// Every candidate a provider returned for an item; the full candidate list
/// the correction UI browses. `is_selected` marks the currently-applied one.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "provider_matches")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub media_item_id: Uuid,
    /// FK -> metadata_sources.key (or "user" for a manually-entered match).
    pub source_key: String,
    pub external_id: String,
    /// CHECK (item_type IN ('movie','show','season','episode')).
    pub item_type: String,

    pub confidence: f64,
    pub is_selected: bool,

    /// `NormalizedMediaMetadata`, serialized.
    pub normalized_payload: Json,
    /// Raw provider response, kept for debugging/re-normalization.
    pub raw_payload: Json,

    pub created_at: TimeDateTimeWithTimeZone,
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
    #[sea_orm(has_many = "super::metadata_field_values::Entity")]
    MetadataFieldValues,
}

impl Related<super::media_items::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MediaItem.def()
    }
}

impl Related<super::metadata_field_values::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MetadataFieldValues.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
