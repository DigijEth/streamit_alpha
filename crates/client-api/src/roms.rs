//! `/api/v1/roms` — ROM library listing/detail, the ROM image itself, and
//! the player's battery saves and save states.
//!
//! # Why the image has both a URL and a fetch method
//!
//! [`ApiClient::rom_file_url`] exists for a caller that wants to hand the
//! address to something else; [`ApiClient::fetch_rom_range`] exists because
//! the interesting case is a disc image of tens of gigabytes, which no client
//! can hold in memory and no user wants to wait for in full before the game
//! boots. The server serves that endpoint with byte-range support, so a
//! client can pull the chunks it needs, when it needs them, and cache them
//! under the ROM's `content_hash`.
//!
//! [`ApiClient::fetch_rom`] is the whole-file form, and is only appropriate
//! for cartridge-sized images — it buffers the entire response.
//!
//! # Saves are bytes in both directions
//!
//! Neither this crate nor the server interprets a battery save or a save
//! state. Their formats belong to the emulator core that wrote them and
//! change between core versions, so anything that parsed them here would be
//! wrong for some core, and wrong for the same core a version later.
//!
//! Absence is not an error: a game that has never been saved has no save, so
//! the two read methods return `Ok(None)` on the server's `404` rather than
//! `Err`. Every other status still comes back as an error.

use std::fmt::Display;

use api_types::{EmptyResponse, RomDetail, RomListResponse, SaveStateListResponse};

use crate::client::ApiClient;
use crate::error::{ApiError, ApiResult};

/// Turns "the server says there is nothing here" into `None`, leaving every
/// other failure an error. See this module's doc comment.
fn absent_is_none(result: ApiResult<Vec<u8>>) -> ApiResult<Option<Vec<u8>>> {
    match result {
        Ok(bytes) => Ok(Some(bytes)),
        Err(ApiError::Status { status: 404, .. }) => Ok(None),
        Err(err) => Err(err),
    }
}

impl ApiClient {
    /// Every ROM in one library.
    pub async fn list_roms(&self, library_id: impl Display) -> ApiResult<RomListResponse> {
        self.get_json_query("/roms", &[("library_id", Some(library_id.to_string()))])
            .await
    }

    pub async fn get_rom(&self, rom_id: impl Display) -> ApiResult<RomDetail> {
        self.get_json(&format!("/roms/{rom_id}")).await
    }

    /// Address of the ROM image itself. Range requests are supported there;
    /// this method only builds the URL and makes no request.
    pub fn rom_file_url(&self, rom_id: impl Display) -> String {
        self.url(&format!("/roms/{rom_id}/file"))
    }

    /// The whole ROM image, buffered in memory. Only use this for cartridge
    /// dumps — see [`Self::fetch_rom_range`] for anything disc-sized.
    pub async fn fetch_rom(&self, rom_id: impl Display) -> ApiResult<Vec<u8>> {
        self.get_bytes(&format!("/roms/{rom_id}/file"), None).await
    }

    /// One byte range of the ROM image, `start` and `end` both inclusive —
    /// the same convention HTTP's own `Range` header uses, so a caller
    /// working from a file offset table does not have to convert.
    ///
    /// A range whose end runs past the end of the image is served clamped to
    /// the last byte rather than refused, so a caller reading fixed-size
    /// chunks does not need to special-case the final one.
    pub async fn fetch_rom_range(
        &self,
        rom_id: impl Display,
        start: u64,
        end: u64,
    ) -> ApiResult<Vec<u8>> {
        self.get_bytes(
            &format!("/roms/{rom_id}/file"),
            Some(&format!("bytes={start}-{end}")),
        )
        .await
    }

    /// Everything from `start` to the end of the image.
    pub async fn fetch_rom_from(&self, rom_id: impl Display, start: u64) -> ApiResult<Vec<u8>> {
        self.get_bytes(
            &format!("/roms/{rom_id}/file"),
            Some(&format!("bytes={start}-")),
        )
        .await
    }

    /// The battery save for this ROM, or `None` when the game has never been
    /// saved.
    pub async fn get_rom_save(&self, rom_id: impl Display) -> ApiResult<Option<Vec<u8>>> {
        absent_is_none(self.get_bytes(&format!("/roms/{rom_id}/save"), None).await)
    }

    /// Replaces the battery save for this ROM. The previous save survives a
    /// failed or interrupted upload — the server only swaps it in once the
    /// whole body has arrived.
    pub async fn put_rom_save(&self, rom_id: impl Display, save: &[u8]) -> ApiResult<EmptyResponse> {
        self.put_bytes(&format!("/roms/{rom_id}/save"), save).await
    }

    /// The save state in `slot`, or `None` when that slot is empty.
    pub async fn get_rom_save_state(
        &self,
        rom_id: impl Display,
        slot: i32,
    ) -> ApiResult<Option<Vec<u8>>> {
        absent_is_none(
            self.get_bytes(&format!("/roms/{rom_id}/state/{slot}"), None)
                .await,
        )
    }

    /// Replaces the save state in `slot`.
    pub async fn put_rom_save_state(
        &self,
        rom_id: impl Display,
        slot: i32,
        state: &[u8],
    ) -> ApiResult<EmptyResponse> {
        self.put_bytes(&format!("/roms/{rom_id}/state/{slot}"), state)
            .await
    }

    /// Which state slots are occupied, with their sizes and write times —
    /// enough to render a slot picker without fetching any state's contents.
    pub async fn list_rom_save_states(
        &self,
        rom_id: impl Display,
    ) -> ApiResult<SaveStateListResponse> {
        self.get_json(&format!("/roms/{rom_id}/states")).await
    }
}
