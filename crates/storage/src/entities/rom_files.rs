use sea_orm::entity::prelude::*;

/// Game-identity record for one ROM file: a 1:1 extension of `media_files`
/// holding the fields that only mean something for a cartridge dump or a
/// disc image. See `m20250109_000001_rom_files` for why these are a separate
/// table rather than more nullable columns on `media_files`.
///
/// The primary key *is* `media_files.id` — the ROM API's `{id}` and this
/// row's key are the same value, so no translation step exists to get wrong.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "rom_files")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub media_file_id: Uuid,

    /// Console name as written by `media_scanner::mapping::rom_system_to_str`
    /// — a stable text token, not a CHECK-constrained enum. The systems a
    /// ROM library can hold are open-ended (`RomSystem::Other` exists
    /// precisely because new ones keep appearing), and a new console must
    /// not need a migration.
    pub system: String,

    /// The game's own identifier where the medium carries one: a PlayStation
    /// serial (`SCUS-94163`), a GameCube/Wii disc id (`GALE01`), a GBA or
    /// N64 game code, a Mega Drive serial. `NULL` for every system whose
    /// dumps carry no serial at all — inventing one would produce a join key
    /// that matches nothing.
    pub game_id: Option<String>,

    /// Territory the release was made for, as `rom_identify::Region`'s
    /// display name (`"USA"`, `"Japan"`, `"World"`, ...). `NULL` when
    /// neither the header nor the filename said.
    pub region: Option<String>,

    /// SHA-256 of the file exactly as stored, lowercase hex. Computed once,
    /// at scan time, and never recomputed to serve a request: this is the
    /// client's cache key for the bytes `GET /roms/{id}/file` returns, and a
    /// dual-layer disc image would have to be read in full to produce it.
    pub content_hash: String,

    /// `true` when the file itself said what game it is — a disc header, a
    /// boot record, a cartridge header. `false` when the filename was all
    /// there was, in which case `title` on the owning `media_items` row is a
    /// cleaned filename and `game_id` is almost always `NULL`.
    pub identified: bool,

    /// The title the medium carries internally, kept even when the filename
    /// supplied the display title. Cartridge and disc header titles are
    /// fixed-width and truncate, so they read badly in a list, but they are
    /// worth indexing for search and worth showing when nothing else exists.
    pub internal_title: Option<String>,

    /// Why identification produced nothing, in wording fit to show a user —
    /// a compressed container that would have to be converted first, or the
    /// reason the disc structure yielded no id. `NULL` on a clean
    /// identification.
    pub identify_note: Option<String>,

    /// Player count and release year for the game. Nothing writes these at
    /// scan time: no disc or cartridge header records either, and no game
    /// metadata provider exists yet. They live here rather than on
    /// `media_items` because `media_items.year` belongs to the metadata
    /// correction workflow's locking and history machinery, which a value
    /// written straight from a game catalogue would bypass.
    pub players: Option<i32>,
    pub release_year: Option<i32>,

    pub created_at: TimeDateTimeWithTimeZone,
    pub updated_at: TimeDateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::media_files::Entity",
        from = "Column::MediaFileId",
        to = "super::media_files::Column::Id",
        on_delete = "Cascade"
    )]
    MediaFile,
}

impl Related<super::media_files::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MediaFile.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
