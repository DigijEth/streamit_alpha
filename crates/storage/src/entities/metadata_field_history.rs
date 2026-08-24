use sea_orm::entity::prelude::*;

/// Audit trail of every field change, including `'rescan_skipped_locked'`
/// entries so it's visible *why* something didn't update.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "metadata_field_history")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub media_item_id: Uuid,
    pub field_name: String,
    /// CHECK (change_kind IN
    ///   ('created','updated','manual_override','locked','unlocked','rescan_skipped_locked')).
    pub change_kind: String,
    pub old_value: Option<Json>,
    pub new_value: Option<Json>,
    pub source_key: Option<String>,
    pub changed_by: Option<Uuid>,
    pub changed_at: TimeDateTimeWithTimeZone,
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
        belongs_to = "super::users::Entity",
        from = "Column::ChangedBy",
        to = "super::users::Column::Id",
        on_delete = "SetNull"
    )]
    ChangedByUser,
}

impl Related<super::media_items::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MediaItem.def()
    }
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ChangedByUser.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
