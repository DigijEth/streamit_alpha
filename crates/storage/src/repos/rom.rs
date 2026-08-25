//! `rom_files` — the game-identity extension of `media_files`, plus the
//! joined read model the ROM API serves.
//!
//! A ROM is spread over three rows on purpose (see
//! `m20250109_000001_rom_files`): `media_items` holds library membership and
//! the display fields, `media_files` holds the path and the size/mtime the
//! byte-range serving needs, and `rom_files` holds the identity. Every
//! endpoint in the ROM API wants a mixture of all three, so rather than make
//! each of them issue three lookups and reassemble the result, this module
//! exposes one flattened [`RomRecord`] read by a single joined query.
//!
//! `storage` does not depend on `rom-identify`: `system` and `region` arrive
//! and leave as text, and the mapping to and from
//! `rom_identify::{RomSystem, Region}` lives in `media_scanner::mapping`,
//! exactly where the `stereo_format` mapping already lives.

use async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, FromQueryResult, JoinType, QueryFilter, QueryOrder,
    QuerySelect, RelationTrait, Select, Set,
};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::entities::{media_files, media_items, rom_files};
use crate::error::Result;
use crate::StreamitStorage;

/// The identity fields a scan writes for one ROM file. Everything on it is
/// derived from the file's own bytes or its name; nothing here comes from a
/// metadata provider.
#[derive(Debug, Default, Clone)]
pub struct RomIdentitySeed {
    /// Console name as text — see `rom_files::Model::system`.
    pub system: String,
    pub game_id: Option<String>,
    pub region: Option<String>,
    /// SHA-256 of the file exactly as stored, lowercase hex.
    pub content_hash: String,
    /// `false` when the filename was the only source of a title.
    pub identified: bool,
    pub internal_title: Option<String>,
    /// User-facing explanation of why identification produced nothing.
    pub identify_note: Option<String>,
    /// Left `None` by the scanner — see `rom_files::Model::players`.
    pub players: Option<i32>,
    pub release_year: Option<i32>,
}

/// One ROM, flattened across `rom_files`, `media_files` and `media_items`.
///
/// Field names are the query's column aliases, so the struct and the
/// `SELECT` list have to stay in step — see `rom_record_query`.
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
pub struct RomRecord {
    /// The ROM's id everywhere in the API: also its `media_files.id`.
    pub media_file_id: Uuid,
    pub media_item_id: Uuid,
    pub library_id: Uuid,

    /// The real game title where identification found one, else the cleaned
    /// filename. Lives on `media_items` because it is the display title for
    /// the item, the same as for a movie.
    pub title: String,
    pub path: String,
    pub size_bytes: Option<i64>,

    pub system: String,
    pub game_id: Option<String>,
    pub region: Option<String>,
    pub content_hash: String,
    pub identified: bool,
    pub internal_title: Option<String>,
    pub identify_note: Option<String>,
    pub players: Option<i32>,
    pub release_year: Option<i32>,

    /// `media_items.overview` — owned by the metadata correction workflow,
    /// unlike [`RomRecord::release_year`], which is the ROM's own record.
    pub description: Option<String>,
    /// `media_items.year`, kept distinct from `release_year` for the same
    /// reason: two different writers, two different columns.
    pub item_year: Option<i32>,
    /// `media_items.primary_poster_path`.
    pub box_art_path: Option<String>,
}

#[async_trait]
pub trait RomRepository {
    /// Every ROM in `library_id`, ordered by display title so the listing is
    /// stable between calls without the caller sorting it again.
    async fn list_roms_by_library(&self, library_id: Uuid) -> Result<Vec<RomRecord>>;

    /// One ROM by its id — which is its `media_files.id`. `None` both when
    /// no such file exists and when the file exists but is not a ROM (no
    /// `rom_files` row), because to a ROM endpoint those are the same answer.
    async fn get_rom(&self, media_file_id: Uuid) -> Result<Option<RomRecord>>;

    /// Every ROM whose stored bytes hash to `content_hash`.
    ///
    /// A `Vec`, not an `Option`: the hash is deliberately not unique. The
    /// same dump can sit in two libraries, or twice in one under different
    /// names, and a scan must not fail on that. A caller that wants "any one
    /// of them" takes the first; a caller that wants to warn about
    /// duplicates has what it needs.
    async fn find_roms_by_content_hash(&self, content_hash: &str) -> Result<Vec<RomRecord>>;

    /// The raw identity row, without the join. Used by the scanner's
    /// staleness check, which only needs to know whether an identity was
    /// ever recorded for this file.
    async fn get_rom_file(&self, media_file_id: Uuid) -> Result<Option<rom_files::Model>>;

    /// Creates or replaces the identity row for `media_file_id`. Every field
    /// is overwritten: the seed is the complete result of re-reading the
    /// file, so a partial update would leave stale identity from a previous
    /// scan mixed in with fresh identity from this one.
    async fn upsert_rom_file(
        &self,
        media_file_id: Uuid,
        seed: RomIdentitySeed,
    ) -> Result<rom_files::Model>;
}

/// The `SELECT` behind every [`RomRecord`] read: `rom_files` inner-joined to
/// its `media_files` row and on to that row's `media_items` row.
///
/// Both joins are inner. A `rom_files` row without a `media_files` row
/// cannot exist (the FK is its own primary key, `ON DELETE CASCADE`), and a
/// `media_files` row without a `media_items` row cannot either, so an outer
/// join would only add NULL handling for states the schema forbids.
fn rom_record_query() -> Select<rom_files::Entity> {
    rom_files::Entity::find()
        .select_only()
        .column(rom_files::Column::MediaFileId)
        .column(rom_files::Column::System)
        .column(rom_files::Column::GameId)
        .column(rom_files::Column::Region)
        .column(rom_files::Column::ContentHash)
        .column(rom_files::Column::Identified)
        .column(rom_files::Column::InternalTitle)
        .column(rom_files::Column::IdentifyNote)
        .column(rom_files::Column::Players)
        .column(rom_files::Column::ReleaseYear)
        .column_as(media_files::Column::MediaItemId, "media_item_id")
        .column_as(media_files::Column::Path, "path")
        .column_as(media_files::Column::SizeBytes, "size_bytes")
        .column_as(media_items::Column::LibraryId, "library_id")
        .column_as(media_items::Column::Title, "title")
        .column_as(media_items::Column::Overview, "description")
        .column_as(media_items::Column::Year, "item_year")
        .column_as(media_items::Column::PrimaryPosterPath, "box_art_path")
        .join(JoinType::InnerJoin, rom_files::Relation::MediaFile.def())
        .join(JoinType::InnerJoin, media_files::Relation::MediaItem.def())
}

#[async_trait]
impl RomRepository for StreamitStorage {
    async fn list_roms_by_library(&self, library_id: Uuid) -> Result<Vec<RomRecord>> {
        Ok(rom_record_query()
            .filter(media_items::Column::LibraryId.eq(library_id))
            .order_by_asc(media_items::Column::Title)
            .order_by_asc(media_files::Column::Path)
            .into_model::<RomRecord>()
            .all(&self.conn)
            .await?)
    }

    async fn get_rom(&self, media_file_id: Uuid) -> Result<Option<RomRecord>> {
        Ok(rom_record_query()
            .filter(rom_files::Column::MediaFileId.eq(media_file_id))
            .into_model::<RomRecord>()
            .one(&self.conn)
            .await?)
    }

    async fn find_roms_by_content_hash(&self, content_hash: &str) -> Result<Vec<RomRecord>> {
        Ok(rom_record_query()
            .filter(rom_files::Column::ContentHash.eq(content_hash))
            .order_by_asc(media_files::Column::Path)
            .into_model::<RomRecord>()
            .all(&self.conn)
            .await?)
    }

    async fn get_rom_file(&self, media_file_id: Uuid) -> Result<Option<rom_files::Model>> {
        Ok(rom_files::Entity::find_by_id(media_file_id)
            .one(&self.conn)
            .await?)
    }

    async fn upsert_rom_file(
        &self,
        media_file_id: Uuid,
        seed: RomIdentitySeed,
    ) -> Result<rom_files::Model> {
        let now = OffsetDateTime::now_utc();

        if let Some(existing) = self.get_rom_file(media_file_id).await? {
            let created_at = existing.created_at;
            let mut active: rom_files::ActiveModel = existing.into();
            active.system = Set(seed.system);
            active.game_id = Set(seed.game_id);
            active.region = Set(seed.region);
            active.content_hash = Set(seed.content_hash);
            active.identified = Set(seed.identified);
            active.internal_title = Set(seed.internal_title);
            active.identify_note = Set(seed.identify_note);
            active.players = Set(seed.players);
            active.release_year = Set(seed.release_year);
            active.created_at = Set(created_at);
            active.updated_at = Set(now);
            return Ok(active.update(&self.conn).await?);
        }

        let model = rom_files::ActiveModel {
            media_file_id: Set(media_file_id),
            system: Set(seed.system),
            game_id: Set(seed.game_id),
            region: Set(seed.region),
            content_hash: Set(seed.content_hash),
            identified: Set(seed.identified),
            internal_title: Set(seed.internal_title),
            identify_note: Set(seed.identify_note),
            players: Set(seed.players),
            release_year: Set(seed.release_year),
            created_at: Set(now),
            updated_at: Set(now),
        };
        Ok(model.insert(&self.conn).await?)
    }
}
