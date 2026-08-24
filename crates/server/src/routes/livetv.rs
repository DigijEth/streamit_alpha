//! `/api/v1/livetv` — mounted but inert: every route returns `501 Not
//! Implemented`, per `PHASE1_DESIGN.md`'s "Live TV (Xfinity): inert
//! placeholder module + reserved API namespace only. No functional design
//! in Phase 1." There's no `livetv` crate in this workspace to call into
//! (the design doc's cargo layout names one, but it was never scaffolded
//! in this build) — this router is purely a namespace reservation living
//! directly in `server`.

use axum::http::StatusCode;
use axum::routing::any;
use axum::Router;
use axum::Json;

use plugin_api::AppState;

async fn not_implemented() -> (StatusCode, Json<api_types::ApiError>) {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(api_types::ApiError {
            error: "not_implemented".to_string(),
            message: "Live TV is a reserved namespace only in Phase 1 — no functional \
                      implementation exists yet."
                .to_string(),
        }),
    )
}

pub fn router() -> Router<AppState> {
    Router::new().fallback(any(not_implemented))
}
