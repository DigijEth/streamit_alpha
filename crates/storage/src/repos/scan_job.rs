use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::{scan_job_items, scan_jobs};
use crate::error::{Result, StorageError};
use crate::StreamitStorage;

#[async_trait]
pub trait ScanJobRepository {
    async fn start_scan_job(&self, library_id: Uuid) -> Result<scan_jobs::Model>;
    async fn get_scan_job(&self, id: Uuid) -> Result<Option<scan_jobs::Model>>;
    async fn list_scan_jobs(&self, library_id: Uuid) -> Result<Vec<scan_jobs::Model>>;
    async fn set_scan_job_status(&self, id: Uuid, status: &str) -> Result<()>;
    async fn finish_scan_job(&self, id: Uuid, error: Option<String>) -> Result<()>;
    async fn increment_scan_counters(
        &self,
        id: Uuid,
        found: i32,
        created: i32,
        updated: i32,
        failed: i32,
    ) -> Result<()>;

    /// Logs one file's scan outcome, including `'skipped_locked'` entries
    /// for auditability (see correction workflow step 4 in the design doc).
    async fn add_scan_job_item(
        &self,
        scan_job_id: Uuid,
        media_item_id: Option<Uuid>,
        file_path: &str,
        outcome: &str,
        detail: Option<String>,
    ) -> Result<scan_job_items::Model>;
    async fn list_scan_job_items(&self, scan_job_id: Uuid) -> Result<Vec<scan_job_items::Model>>;
}

#[async_trait]
impl ScanJobRepository for StreamitStorage {
    async fn start_scan_job(&self, library_id: Uuid) -> Result<scan_jobs::Model> {
        let model = scan_jobs::ActiveModel {
            id: Set(Uuid::new_v4()),
            library_id: Set(library_id),
            status: Set("running".to_owned()),
            items_found: Set(0),
            items_created: Set(0),
            items_updated: Set(0),
            items_failed: Set(0),
            started_at: Set(OffsetDateTime::now_utc()),
            finished_at: Set(None),
            error: Set(None),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn get_scan_job(&self, id: Uuid) -> Result<Option<scan_jobs::Model>> {
        Ok(scan_jobs::Entity::find_by_id(id).one(&self.conn).await?)
    }

    async fn list_scan_jobs(&self, library_id: Uuid) -> Result<Vec<scan_jobs::Model>> {
        Ok(scan_jobs::Entity::find()
            .filter(scan_jobs::Column::LibraryId.eq(library_id))
            .order_by_desc(scan_jobs::Column::StartedAt)
            .all(&self.conn)
            .await?)
    }

    async fn set_scan_job_status(&self, id: Uuid, status: &str) -> Result<()> {
        let existing = self
            .get_scan_job(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("scan_job {id}")))?;
        let mut active: scan_jobs::ActiveModel = existing.into();
        active.status = Set(status.to_owned());
        active.update(&self.conn).await?;
        Ok(())
    }

    async fn finish_scan_job(&self, id: Uuid, error: Option<String>) -> Result<()> {
        let existing = self
            .get_scan_job(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("scan_job {id}")))?;
        let mut active: scan_jobs::ActiveModel = existing.into();
        active.status = Set(if error.is_some() {
            "failed".to_owned()
        } else {
            "completed".to_owned()
        });
        active.finished_at = Set(Some(OffsetDateTime::now_utc()));
        active.error = Set(error);
        active.update(&self.conn).await?;
        Ok(())
    }

    async fn increment_scan_counters(
        &self,
        id: Uuid,
        found: i32,
        created: i32,
        updated: i32,
        failed: i32,
    ) -> Result<()> {
        let existing = self
            .get_scan_job(id)
            .await?
            .ok_or_else(|| StorageError::NotFound(format!("scan_job {id}")))?;
        let mut active: scan_jobs::ActiveModel = existing.clone().into();
        active.items_found = Set(existing.items_found + found);
        active.items_created = Set(existing.items_created + created);
        active.items_updated = Set(existing.items_updated + updated);
        active.items_failed = Set(existing.items_failed + failed);
        active.update(&self.conn).await?;
        Ok(())
    }

    async fn add_scan_job_item(
        &self,
        scan_job_id: Uuid,
        media_item_id: Option<Uuid>,
        file_path: &str,
        outcome: &str,
        detail: Option<String>,
    ) -> Result<scan_job_items::Model> {
        let model = scan_job_items::ActiveModel {
            id: Set(Uuid::new_v4()),
            scan_job_id: Set(scan_job_id),
            media_item_id: Set(media_item_id),
            file_path: Set(file_path.to_owned()),
            outcome: Set(outcome.to_owned()),
            detail: Set(detail),
            created_at: Set(OffsetDateTime::now_utc()),
        };
        Ok(model.insert(&self.conn).await?)
    }

    async fn list_scan_job_items(&self, scan_job_id: Uuid) -> Result<Vec<scan_job_items::Model>> {
        Ok(scan_job_items::Entity::find()
            .filter(scan_job_items::Column::ScanJobId.eq(scan_job_id))
            .all(&self.conn)
            .await?)
    }
}
