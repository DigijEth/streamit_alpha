//! `/api/v1/roms` — ROM library listing/detail, the ROM image itself, and
//! the player's battery saves and save states.
//!
//! # The image is served by the same code path as a movie
//!
//! `GET /roms/{id}/file` hands the file to [`streaming::serve_file`], the
//! byte-range serving `routes::playback`'s direct play already uses. A
//! dual-layer disc image is 8 GiB and a client cannot hold one in memory, so
//! partial requests are not an optimisation here — they are the only way the
//! endpoint is usable at all. A second range implementation would be a
//! second set of off-by-one bugs for no gain.
//!
//! The one case `serve_file` cannot answer on its own is a range whose
//! *start* is past the end of the file. It reports that as an error, and the
//! generic error mapping would turn it into a `500`, which tells a client
//! nothing. RFC 7233 §4.4 says `416` with `Content-Range: bytes * /len`, so
//! that case is caught here and answered properly — see
//! [`range_not_satisfiable`]. A range whose *end* runs past the end is a
//! different thing and is served clamped, which is what lets a client read
//! in fixed-size chunks without special-casing the last one.
//!
//! # Saves live on the filesystem, keyed by content hash
//!
//! A battery save is the player's actual progress and a save state can be
//! tens of megabytes. Neither belongs in a database row: serving one from a
//! row means materialising the whole blob in memory on both the write and
//! the read, where a file streams in both directions and gets range support
//! for free from the same [`streaming::serve_file`] the image uses.
//!
//! The layout is:
//!
//! ```text
//! <data_dir>/rom-saves/<user_id>/<content_hash>/battery.sav
//! <data_dir>/rom-saves/<user_id>/<content_hash>/state-<slot>.state
//! ```
//!
//! **Keyed by content hash, not by ROM id.** The id is a `media_files` row,
//! and a rescan after a rename can retire that row and mint a new one — a
//! save keyed on it would be orphaned by a file rename, which is exactly the
//! thing a player must never lose. The hash is the identity of the bytes:
//! rename the file, move it between libraries, re-add the library from
//! scratch, and the same dump still finds the same saves. It also means a
//! user who owns the same dump twice sees one shared save, which is the
//! right answer — it is the same game.
//!
//! **Keyed by user.** Two people on one server playing the same game are two
//! separate runs of it, and progress that overwrote itself between them
//! would be a data-loss bug. With multi-user off, every request resolves to
//! the same implicit identity (see `crate::auth`), so this collapses to a
//! single set of saves and costs nothing.
//!
//! The root is derived from `config.storage_dirs.data_dir` — the same value
//! `main.rs` derives the transcode/trickplay/subtitle directories from —
//! rather than from a new `AppState` field, so nothing outside this module
//! has to be wired up for saves to work.
//!
//! # Nothing here interprets a save
//!
//! Battery saves and save states are opaque bytes in, opaque bytes out.
//! Their formats belong to the emulator core that wrote them, differ between
//! cores for the same console, and change between versions of one core.
//! Anything that parsed, validated, or converted them would be wrong for
//! some core and wrong for the same core a version later. The server's job
//! is to store the bytes it was handed and return them unchanged.
//!
//! # Uploads are streamed, bounded, and swapped in atomically
//!
//! A `PUT` body is written to a temporary file in the destination directory
//! as it arrives, counted against a ceiling, and only renamed over the real
//! save once the whole body is on disk and flushed. Three properties follow,
//! all of which matter for something that represents hours of play:
//!
//! - An interrupted or oversized upload never destroys the previous save.
//! - The server never holds a whole save state in memory.
//! - A reader never observes a half-written save, because the rename is
//!   atomic and replaces the destination on every platform this runs on.
//!
//! The ceiling is enforced by counting bytes here rather than by a body-limit
//! layer: a layer that aborts mid-body leaves the client with a bare
//! connection reset instead of a JSON `413`, and the temporary file would
//! still need cleaning up in this module either way. A `Content-Length` that
//! already exceeds the ceiling is refused before a byte is read.
//!
//! A refused upload is then drained rather than abandoned — see [`drain`] for
//! why a client that is still writing would otherwise never see the error it
//! needs.

use std::path::{Path as FsPath, PathBuf};

use axum::body::{Body, BodyDataStream};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};
use futures::StreamExt;
use serde::Deserialize;
use time::OffsetDateTime;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use api_types::{
    EmptyResponse, RomDetail, RomListResponse, RomSummary, SaveStateListResponse,
    SaveStateSummary,
};
use media_scanner::mapping::str_to_wire_rom_system;
use plugin_api::AppState;
use storage::MediaItemRepository;
use storage::repos::rom::{RomRecord, RomRepository};

use crate::auth::AuthUser;
use crate::error::ApiError;

/// Ceiling for a battery save. The largest real one is a PlayStation 2
/// memory card at 8 MiB; everything else — SRAM, EEPROM, a Dreamcast VMU —
/// is orders of magnitude smaller. 16 MiB leaves room for a core that writes
/// a card image with its own container around it while still being small
/// enough that a hostile upload cannot fill a disk.
const MAX_BATTERY_SAVE_BYTES: u64 = 16 * 1024 * 1024;

/// Ceiling for a save state. A state is a snapshot of console RAM plus core
/// bookkeeping, so the bound comes from the largest console a ROM library
/// here covers: the Wii's 24 MiB MEM1 + 64 MiB MEM2. 128 MiB carries that
/// uncompressed with room for framebuffers and core state on top.
const MAX_SAVE_STATE_BYTES: u64 = 128 * 1024 * 1024;

/// Highest addressable state slot. Slots are a front-end affordance ("save
/// to slot 3"), not storage — a bound exists so a client cannot mint an
/// unbounded number of files under one ROM, and 100 is far past what any
/// emulator front-end's slot UI offers.
const MAX_SAVE_STATE_SLOT: i32 = 99;

/// ROM images, saves, and states are all opaque binary. Sending anything
/// more specific would be a claim about the contents that this server has no
/// basis for.
const BINARY_CONTENT_TYPE: &str = "application/octet-stream";

/// How much of an already-refused upload is read and thrown away so the
/// client can still receive the error response — see [`drain`]. Twice the
/// largest accepted body, so a client that overshot a limit is still heard
/// out, while one that streams without end is not.
const MAX_DRAIN_BYTES: u64 = 2 * MAX_SAVE_STATE_BYTES;

const SAVE_DIR_NAME: &str = "rom-saves";
const BATTERY_SAVE_FILE: &str = "battery.sav";
const STATE_FILE_PREFIX: &str = "state-";
const STATE_FILE_SUFFIX: &str = ".state";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_roms))
        .route("/:id", get(get_rom))
        .route("/:id/file", get(get_rom_file))
        .route("/:id/save", get(get_rom_save).put(put_rom_save))
        .route("/:id/states", get(list_rom_save_states))
        .route(
            "/:id/state/:slot",
            get(get_rom_save_state).put(put_rom_save_state),
        )
}

#[derive(Debug, Deserialize)]
pub struct ListRomsParams {
    pub library_id: Uuid,
}

pub async fn list_roms(
    _user: AuthUser,
    State(state): State<AppState>,
    Query(params): Query<ListRomsParams>,
) -> Result<Json<RomListResponse>, ApiError> {
    let mut records = state.storage.list_roms_by_library(params.library_id).await?;

    // One game, one entry — even when the same content sits at several paths.
    // Identical bytes are the same game whatever the file is called or where
    // it lives, so the content hash is the identity and everything else is a
    // duplicate copy. The alternates are not lost: they remain selectable as
    // the source for a launch.
    {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        records.retain(|record| seen.insert(record.content_hash.clone()));
    }

    // Genres for the whole listing in one query, so the games view can group
    // by genre as well as by system without a request per title.
    let item_ids: Vec<Uuid> = records.iter().map(|record| record.media_item_id).collect();
    let genre_rows = state
        .storage
        .list_field_for_items(&item_ids, "genres")
        .await?;
    let mut genres_by_item: std::collections::HashMap<Uuid, Vec<String>> =
        std::collections::HashMap::new();
    for row in genre_rows {
        if let Ok(genres) = serde_json::from_value::<Vec<String>>(row.value.clone()) {
            genres_by_item.insert(row.media_item_id, genres);
        }
    }

    Ok(Json(RomListResponse {
        roms: records
            .iter()
            .map(|record| {
                let mut summary = to_summary(record);
                summary.genres = genres_by_item
                    .get(&record.media_item_id)
                    .cloned()
                    .unwrap_or_default();
                summary
            })
            .collect(),
    }))
}

pub async fn get_rom(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<RomDetail>, ApiError> {
    let record = load_rom(&state, id).await?;
    Ok(Json(to_detail(&record)))
}

/// The ROM image itself, with byte ranges — see this module's doc comment.
pub async fn get_rom_file(
    _user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let record = load_rom(&state, id).await?;
    let path = PathBuf::from(&record.path);

    // A library whose drive is unplugged, or a file deleted since the last
    // scan, is a missing ROM and not a server fault — without this check
    // `serve_file`'s open failure would surface as a `500`.
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return Err(ApiError::NotFound(format!(
            "rom {id} is no longer at its recorded path"
        )));
    }

    let mut response = match streaming::serve_file(&path, &headers, BINARY_CONTENT_TYPE).await {
        Ok(response) => response,
        Err(streaming::StreamingError::RangeNotSatisfiable { total_len }) => {
            return Ok(range_not_satisfiable(total_len))
        }
        Err(err) => return Err(err.into()),
    };

    if let Some(disposition) = content_disposition(&path) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, disposition);
    }
    Ok(response)
}

pub async fn get_rom_save(
    user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let record = load_rom(&state, id).await?;
    let path = save_dir(&state, user.user_id, &record)?.join(BATTERY_SAVE_FILE);
    serve_blob(&path, &headers, &format!("rom {id} has no battery save")).await
}

pub async fn put_rom_save(
    user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<EmptyResponse>, ApiError> {
    let record = load_rom(&state, id).await?;
    let dir = save_dir(&state, user.user_id, &record)?;
    let written = store_blob(
        &dir,
        BATTERY_SAVE_FILE,
        &headers,
        body,
        MAX_BATTERY_SAVE_BYTES,
        "battery save",
    )
    .await?;
    tracing::debug!(rom = %id, bytes = written, "stored battery save");
    Ok(Json(EmptyResponse {}))
}

pub async fn get_rom_save_state(
    user: AuthUser,
    State(state): State<AppState>,
    Path((id, slot)): Path<(Uuid, i32)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let slot = validate_slot(slot)?;
    let record = load_rom(&state, id).await?;
    let path = save_dir(&state, user.user_id, &record)?.join(state_file_name(slot));
    serve_blob(&path, &headers, &format!("rom {id} has no state in slot {slot}")).await
}

pub async fn put_rom_save_state(
    user: AuthUser,
    State(state): State<AppState>,
    Path((id, slot)): Path<(Uuid, i32)>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<EmptyResponse>, ApiError> {
    let slot = validate_slot(slot)?;
    let record = load_rom(&state, id).await?;
    let dir = save_dir(&state, user.user_id, &record)?;
    let written = store_blob(
        &dir,
        &state_file_name(slot),
        &headers,
        body,
        MAX_SAVE_STATE_BYTES,
        "save state",
    )
    .await?;
    tracing::debug!(rom = %id, slot, bytes = written, "stored save state");
    Ok(Json(EmptyResponse {}))
}

/// Which slots are occupied, read from the directory rather than from a
/// table.
///
/// The files are the record. A row alongside them could disagree with what
/// is on disk — after a restore from backup, a manually deleted file, or a
/// crash between the write and the insert — and then a client would be shown
/// slots that cannot be loaded. Listing a directory of at most
/// [`MAX_SAVE_STATE_SLOT`] + 1 entries costs nothing.
pub async fn list_rom_save_states(
    user: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<SaveStateListResponse>, ApiError> {
    let record = load_rom(&state, id).await?;
    let dir = save_dir(&state, user.user_id, &record)?;

    let mut states = Vec::new();
    // A ROM that has never been saved has no directory at all, which is an
    // empty listing rather than an error.
    let mut entries = match tokio::fs::read_dir(&dir).await {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Json(SaveStateListResponse { states }))
        }
        Err(err) => return Err(ApiError::Internal(format!("reading {}: {err}", dir.display()))),
    };

    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|err| ApiError::Internal(format!("reading {}: {err}", dir.display())))?
    {
        let name = entry.file_name();
        let Some(slot) = name.to_str().and_then(slot_from_file_name) else {
            continue;
        };
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        states.push(SaveStateSummary {
            slot,
            created_at: meta
                .modified()
                .map(OffsetDateTime::from)
                .unwrap_or_else(|_| OffsetDateTime::now_utc()),
            size_bytes: meta.len() as i64,
        });
    }

    states.sort_by_key(|summary| summary.slot);
    Ok(Json(SaveStateListResponse { states }))
}

// --- shared helpers ------------------------------------------------------

async fn load_rom(state: &AppState, id: Uuid) -> Result<RomRecord, ApiError> {
    state
        .storage
        .get_rom(id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("rom {id}")))
}

fn to_summary(record: &RomRecord) -> RomSummary {
    RomSummary {
        id: record.media_file_id,
        title: record.title.clone(),
        // `rom_files.system` stores the console's display label, which is not
        // the wire slug — the scanner's mapping table owns the translation
        // between the two, so the boundary goes through it rather than
        // parsing the stored text as though it were already a wire token.
        system: str_to_wire_rom_system(&record.system),
        game_id: record.game_id.clone(),
        region: record.region.clone(),
        // The scanner records the size for every file it writes. `0` for the
        // impossible case keeps the field non-optional, which is what the
        // client contract fixes it as — a client renders "0 bytes" rather
        // than failing to parse the listing.
        size_bytes: record.size_bytes.unwrap_or(0),
        content_hash: record.content_hash.clone(),
        // Filled in by the listing handler, which reads genres for the whole
        // page at once.
        genres: Vec::new(),
        identified: record.identified,
    }
}

fn to_detail(record: &RomRecord) -> RomDetail {
    RomDetail {
        summary: to_summary(record),
        path_hint: Some(record.path.clone()),
        players: record.players,
        // `rom_files.release_year` is the ROM's own record and
        // `media_items.year` belongs to the metadata correction workflow.
        // The ROM's own value wins where it exists; the item's year is the
        // fallback so a year a user corrected by hand still shows.
        release_year: record.release_year.or(record.item_year),
        description: record.description.clone(),
        // Passed through exactly as stored, the same as every other item DTO
        // does with `primary_poster_path`. The game providers write it during
        // auto-match, so it is `None` until a ROM has been matched and for any
        // ROM no provider could place.
        box_art_url: record.box_art_path.clone(),
    }
}

/// `416 Range Not Satisfiable` with the `Content-Range: bytes * /len` RFC
/// 7233 §4.4 requires, which is how a client learns the real length and can
/// re-ask correctly.
fn range_not_satisfiable(total_len: u64) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_RANGE,
        HeaderValue::from_str(&format!("bytes */{total_len}"))
            .expect("formatted Content-Range is always valid ASCII"),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response
}

/// A `Content-Disposition` naming the file, for a client that wants to write
/// the download somewhere sensible.
///
/// The filename comes from the library, i.e. from whatever the user named
/// their files, so it is filtered down to printable ASCII with the quote and
/// backslash removed before it is put in a header — a name containing either
/// would let the header be misparsed, and one containing a control character
/// would be rejected outright by `HeaderValue`. A name left empty by that
/// filtering yields no header rather than a broken one.
fn content_disposition(path: &FsPath) -> Option<HeaderValue> {
    let name: String = path
        .file_name()?
        .to_string_lossy()
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .filter(|c| *c != '"' && *c != '\\')
        .collect();
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")).ok()
}

/// Serves a stored blob, or reports its absence as a `404`.
///
/// Goes through [`streaming::serve_file`] like the ROM image does, so a
/// client resuming a partially-downloaded save state can range-request the
/// rest of it instead of starting again.
async fn serve_blob(path: &FsPath, headers: &HeaderMap, missing: &str) -> Result<Response, ApiError> {
    if !tokio::fs::try_exists(path).await.unwrap_or(false) {
        return Err(ApiError::NotFound(missing.to_string()));
    }
    match streaming::serve_file(path, headers, BINARY_CONTENT_TYPE).await {
        Ok(response) => Ok(response),
        Err(streaming::StreamingError::RangeNotSatisfiable { total_len }) => {
            Ok(range_not_satisfiable(total_len))
        }
        Err(err) => Err(err.into()),
    }
}

/// Where this user's saves for this ROM live — see this module's doc comment
/// for why the key is the content hash and the user rather than the ROM id.
///
/// The hash is a value out of the database and the directory name is built
/// from it, so it is checked to be a plain alphanumeric token first. A
/// content hash is a lowercase hex digest and always passes; the check is
/// there so that a corrupted or hand-edited row can never turn into a path
/// that escapes the save root.
fn save_dir(state: &AppState, user_id: Uuid, record: &RomRecord) -> Result<PathBuf, ApiError> {
    let hash = record.content_hash.trim();
    if hash.is_empty() || hash.len() > 128 || !hash.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(ApiError::Internal(format!(
            "rom {} has an unusable content hash, so its saves cannot be located",
            record.media_file_id
        )));
    }
    Ok(FsPath::new(&state.config.storage_dirs.data_dir)
        .join(SAVE_DIR_NAME)
        .join(user_id.to_string())
        .join(hash))
}

fn state_file_name(slot: i32) -> String {
    format!("{STATE_FILE_PREFIX}{slot}{STATE_FILE_SUFFIX}")
}

/// The inverse of [`state_file_name`]. Anything else in the directory — a
/// battery save, an interrupted upload's temporary file — yields `None` and
/// is skipped by the listing.
fn slot_from_file_name(name: &str) -> Option<i32> {
    let digits = name
        .strip_prefix(STATE_FILE_PREFIX)?
        .strip_suffix(STATE_FILE_SUFFIX)?;
    let slot: i32 = digits.parse().ok()?;
    (0..=MAX_SAVE_STATE_SLOT).contains(&slot).then_some(slot)
}

fn validate_slot(slot: i32) -> Result<i32, ApiError> {
    if !(0..=MAX_SAVE_STATE_SLOT).contains(&slot) {
        return Err(ApiError::BadRequest(format!(
            "save state slot must be between 0 and {MAX_SAVE_STATE_SLOT}"
        )));
    }
    Ok(slot)
}

fn too_large(what: &str, max_bytes: u64) -> ApiError {
    ApiError::PayloadTooLarge(format!(
        "{what} exceeds the {} MiB limit",
        max_bytes / (1024 * 1024)
    ))
}

/// Streams a request body into `dir/file_name`, bounded by `max_bytes`.
///
/// See this module's doc comment for the ordering guarantees. Returns the
/// number of bytes stored.
async fn store_blob(
    dir: &FsPath,
    file_name: &str,
    headers: &HeaderMap,
    body: Body,
    max_bytes: u64,
    what: &str,
) -> Result<u64, ApiError> {
    let mut stream = body.into_data_stream();

    if let Some(declared) = declared_length(headers) {
        if declared > max_bytes {
            drain(&mut stream).await;
            return Err(too_large(what, max_bytes));
        }
    }

    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|err| ApiError::Internal(format!("creating {}: {err}", dir.display())))?;

    // The temporary file is in the destination directory, not in a system
    // temp directory: the final step has to be a rename, and a rename across
    // filesystems is not atomic (and on some platforms not permitted at all).
    let temp = dir.join(format!(".incoming-{}", Uuid::new_v4()));

    let written = match stream_to_file(&temp, &mut stream, max_bytes, what).await {
        Ok(written) => written,
        Err(err) => {
            let _ = tokio::fs::remove_file(&temp).await;
            if matches!(err, ApiError::PayloadTooLarge(_)) {
                drain(&mut stream).await;
            }
            return Err(err);
        }
    };

    // An empty upload is refused rather than stored. A zero-byte save is not
    // a state any emulator can load, and taking it would replace real
    // progress with nothing — the one outcome this endpoint must never
    // produce.
    if written == 0 {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(ApiError::BadRequest(format!("{what} upload was empty")));
    }

    let destination = dir.join(file_name);
    if let Err(err) = tokio::fs::rename(&temp, &destination).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(ApiError::Internal(format!(
            "storing {}: {err}",
            destination.display()
        )));
    }

    Ok(written)
}

async fn stream_to_file(
    path: &FsPath,
    stream: &mut BodyDataStream,
    max_bytes: u64,
    what: &str,
) -> Result<u64, ApiError> {
    let file = tokio::fs::File::create(path)
        .await
        .map_err(|err| ApiError::Internal(format!("creating {}: {err}", path.display())))?;
    let mut writer = tokio::io::BufWriter::new(file);

    let mut written: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| {
            // The body stopped arriving: a dropped connection or a client
            // that gave up. Nothing was replaced, so this is the client's
            // problem to retry, not a server fault.
            ApiError::BadRequest(format!("{what} upload ended early: {err}"))
        })?;
        written = written.saturating_add(chunk.len() as u64);
        if written > max_bytes {
            return Err(too_large(what, max_bytes));
        }
        writer
            .write_all(&chunk)
            .await
            .map_err(|err| ApiError::Internal(format!("writing {}: {err}", path.display())))?;
    }

    writer
        .flush()
        .await
        .map_err(|err| ApiError::Internal(format!("writing {}: {err}", path.display())))?;
    // Flushed to the OS is not the same as durable, and this is the player's
    // progress: sync before the rename makes the file whole on disk before
    // anything points at it.
    writer
        .into_inner()
        .sync_all()
        .await
        .map_err(|err| ApiError::Internal(format!("syncing {}: {err}", path.display())))?;

    Ok(written)
}

/// Reads and discards what is left of a body that has already been refused.
///
/// Without this, the handler returns while the client is still writing, the
/// connection is torn down under it, and the client sees a connection reset
/// instead of the `413` explaining what went wrong — the error it needs is
/// the one it never gets. Draining costs nothing for the case it exists for:
/// a client that misjudged a size limit by a little.
///
/// It is bounded because a client that keeps writing forever must not be
/// able to hold a task open forever. Past [`MAX_DRAIN_BYTES`] the response is
/// sent regardless and the connection closes on whatever is still in flight,
/// which is the correct outcome for a sender that will not stop.
async fn drain(stream: &mut BodyDataStream) {
    let mut discarded: u64 = 0;
    while let Some(Ok(chunk)) = stream.next().await {
        discarded = discarded.saturating_add(chunk.len() as u64);
        if discarded >= MAX_DRAIN_BYTES {
            break;
        }
    }
}

/// The body length the client announced, if it announced a usable one. Only
/// an early-refusal hint — a chunked upload has no `Content-Length`, and a
/// dishonest one is caught by the counter in [`stream_to_file`] regardless.
fn declared_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers_with_length(len: u64) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        headers
    }

    #[test]
    fn state_file_names_round_trip() {
        for slot in [0, 1, 9, 42, MAX_SAVE_STATE_SLOT] {
            assert_eq!(slot_from_file_name(&state_file_name(slot)), Some(slot));
        }
    }

    #[test]
    fn non_state_files_are_not_slots() {
        assert_eq!(slot_from_file_name(BATTERY_SAVE_FILE), None);
        assert_eq!(slot_from_file_name(".incoming-abc"), None);
        assert_eq!(slot_from_file_name("state-.state"), None);
        assert_eq!(slot_from_file_name("state-abc.state"), None);
        // Out of range on disk is ignored rather than listed as a slot no
        // client could then address.
        assert_eq!(slot_from_file_name("state-100.state"), None);
        assert_eq!(slot_from_file_name("state--1.state"), None);
    }

    #[test]
    fn slot_bounds_are_enforced() {
        assert!(validate_slot(0).is_ok());
        assert!(validate_slot(MAX_SAVE_STATE_SLOT).is_ok());
        assert!(matches!(validate_slot(-1), Err(ApiError::BadRequest(_))));
        assert!(matches!(
            validate_slot(MAX_SAVE_STATE_SLOT + 1),
            Err(ApiError::BadRequest(_))
        ));
    }

    #[test]
    fn content_disposition_strips_characters_that_would_break_the_header() {
        let value = content_disposition(FsPath::new("/roms/Metroid \"Prime\".iso")).unwrap();
        assert_eq!(value.to_str().unwrap(), "attachment; filename=\"Metroid Prime.iso\"");
    }

    #[test]
    fn content_disposition_is_omitted_when_nothing_printable_survives() {
        assert!(content_disposition(FsPath::new("/roms/\u{1F600}")).is_none());
    }

    #[tokio::test]
    async fn store_blob_writes_the_body_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let written = store_blob(
            dir.path(),
            BATTERY_SAVE_FILE,
            &HeaderMap::new(),
            Body::from(vec![7u8; 2048]),
            MAX_BATTERY_SAVE_BYTES,
            "battery save",
        )
        .await
        .unwrap();

        assert_eq!(written, 2048);
        let stored = tokio::fs::read(dir.path().join(BATTERY_SAVE_FILE)).await.unwrap();
        assert_eq!(stored, vec![7u8; 2048]);

        let mut entries = tokio::fs::read_dir(dir.path()).await.unwrap();
        let mut names = Vec::new();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        assert_eq!(names, vec![BATTERY_SAVE_FILE.to_string()]);
    }

    #[tokio::test]
    async fn oversized_upload_is_refused_and_the_previous_save_survives() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join(BATTERY_SAVE_FILE), b"real progress")
            .await
            .unwrap();

        let err = store_blob(
            dir.path(),
            BATTERY_SAVE_FILE,
            &HeaderMap::new(),
            Body::from(vec![0u8; 4096]),
            1024,
            "battery save",
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::PayloadTooLarge(_)));

        let kept = tokio::fs::read(dir.path().join(BATTERY_SAVE_FILE)).await.unwrap();
        assert_eq!(kept, b"real progress");

        // The partial write was cleaned up, so a refused upload leaves no
        // debris behind to accumulate.
        let mut entries = tokio::fs::read_dir(dir.path()).await.unwrap();
        let mut count = 0;
        while entries.next_entry().await.unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn oversized_content_length_is_refused_before_the_body_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let err = store_blob(
            dir.path(),
            BATTERY_SAVE_FILE,
            &headers_with_length(9_000),
            Body::from(vec![0u8; 9_000]),
            1024,
            "battery save",
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::PayloadTooLarge(_)));
        // Refused before anything was created — not even the directory.
        assert!(!dir.path().join(BATTERY_SAVE_FILE).exists());
    }

    #[tokio::test]
    async fn empty_upload_is_refused_rather_than_replacing_a_real_save() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join(BATTERY_SAVE_FILE), b"real progress")
            .await
            .unwrap();

        let err = store_blob(
            dir.path(),
            BATTERY_SAVE_FILE,
            &HeaderMap::new(),
            Body::empty(),
            MAX_BATTERY_SAVE_BYTES,
            "battery save",
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));

        let kept = tokio::fs::read(dir.path().join(BATTERY_SAVE_FILE)).await.unwrap();
        assert_eq!(kept, b"real progress");
    }

    #[test]
    fn range_not_satisfiable_reports_the_real_length() {
        let response = range_not_satisfiable(4096);
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            response.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes */4096"
        );
    }
}
