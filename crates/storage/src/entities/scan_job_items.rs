use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "scan_job_items")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub scan_job_id: Uuid,
    pub media_item_id: Option<Uuid>,
    pub file_path: String,
    /// CHECK (outcome IN
    ///   ('created','updated','unchanged','matched','needs_review','skipped_locked','failed')).
    pub outcome: String,
    pub detail: Option<String>,
    pub created_at: TimeDateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::scan_jobs::Entity",
        from = "Column::ScanJobId",
        to = "super::scan_jobs::Column::Id",
        on_delete = "Cascade"
    )]
    ScanJob,
    #[sea_orm(
        belongs_to = "super::media_items::Entity",
        from = "Column::MediaItemId",
        to = "super::media_items::Column::Id",
        on_delete = "SetNull"
    )]
    MediaItem,
}

impl Related<super::scan_jobs::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ScanJob.def()
    }
}

impl Related<super::media_items::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MediaItem.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
