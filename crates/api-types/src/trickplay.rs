//! `trickplay_sprites` — scrub-bar preview thumbnails. Records the sprite
//! layout so the player can map a seek-bar position to the right tile
//! without the server doing per-request image work.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrickplaySprite {
    pub id: Uuid,
    pub media_file_id: Uuid,
    pub interval_ms: i64,
    pub sprite_sheet_path: String,
    pub tile_width: i32,
    pub tile_height: i32,
    pub tile_count: i32,
}

/// `GET /items/{id}/trickplay` response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrickplayResponse {
    pub sprite: Option<TrickplaySprite>,
}
