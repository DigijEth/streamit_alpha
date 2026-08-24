//! `/api/v1/events` — SSE endpoint for scan/transcode progress.
//!
//! Minimal working version, as flagged as acceptable for this integration
//! pass: this streams a periodic heartbeat `event: ping` so a client can
//! confirm connectivity and so the endpoint exists and is wired end to
//! end. It is not yet fed by real scan/transcode progress — `main.rs`'s
//! `POST /libraries/{id}/scan` handler runs synchronously today rather
//! than publishing into a broadcast channel this endpoint could subscribe
//! to. A follow-up iteration should add a `tokio::sync::broadcast::Sender`
//! to `AppState` (or a small dedicated `EventBus` type) that scan/transcode
//! code paths publish into, and have this handler forward from a
//! `Receiver` instead of ticking a timer.

use std::convert::Infallible;
use std::time::Duration;

use axum::response::sse::{Event, KeepAlive, Sse};
use futures::stream::Stream;
use tokio_stream::wrappers::IntervalStream;
use tokio_stream::StreamExt as _;

use crate::auth::AuthUser;

pub async fn events(
    _user: AuthUser,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let interval = tokio::time::interval(Duration::from_secs(15));
    let stream = IntervalStream::new(interval).map(|_| Ok(Event::default().event("ping").data("connected")));

    Sse::new(stream).keep_alive(KeepAlive::default())
}
