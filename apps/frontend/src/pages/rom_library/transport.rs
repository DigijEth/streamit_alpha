//! Carries ROM bytes from `client-api` to the fetch crate, across the
//! blocking/async boundary between them.
//!
//! `emu_romfetch::RomTransport` is a blocking trait — it is called from the
//! cache's own fetch thread, and from a reader thread that is parked waiting
//! for a range. `ApiClient` is async and its connection pool belongs to the
//! runtime Dioxus is already running on. Bridging those by starting a second
//! runtime, or by calling `block_on` from the fetch thread, would put a
//! `reqwest` client on a runtime it was not created under, whose failure mode
//! is a dispatch task that has already gone away.
//!
//! So nothing is bridged. The fetch thread sends a *request* down an async
//! channel and blocks on a plain [`std::sync::mpsc`] reply channel;
//! [`RomTransportPump::run`] awaits those requests on the UI executor, where
//! `ApiClient` already works, and sends the bytes back. The only thread that
//! ever blocks is the one whose whole job is to block.
//!
//! The pump ends when every [`ApiRomTransport`] clone is dropped, which
//! happens when the launch worker finishes. A request that arrives after the
//! pump is gone — the page was navigated away from mid-transfer — fails as a
//! transport error rather than hanging, which is what lets a parked reader
//! wake up and report something.

use std::fmt;
use std::sync::mpsc as blocking;

use client_api::{ApiClient, ApiError};
use emu_romfetch::{RomRequest, RomTransport, TransportResult};
use futures::channel::mpsc as channel;
use futures::StreamExt;

/// One read the fetch thread wants performed.
struct BytesRequest {
    rom_id: String,
    /// `None` asks for the whole image, which the server serves without a
    /// `Range` header at all — one fewer thing for it to parse, and the case
    /// every cartridge takes.
    range: Option<(u64, u64)>,
    reply: blocking::Sender<Result<Vec<u8>, ApiError>>,
}

/// The pump is gone, so no answer is coming.
///
/// Its own type rather than a stringly error because
/// [`super::launch`] distinguishes "the page went away" from "the server said
/// no", and the two need different words on screen.
#[derive(Debug)]
pub struct TransportClosed;

impl fmt::Display for TransportClosed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the download was stopped before it finished")
    }
}

impl std::error::Error for TransportClosed {}

/// The fetch-thread half. Cheap to clone; every clone feeds the same pump.
#[derive(Clone)]
pub struct ApiRomTransport {
    requests: channel::UnboundedSender<BytesRequest>,
}

/// The executor half. Holds no client of its own — one is handed to
/// [`RomTransportPump::run`] so the caller can pass the *current* authenticated
/// client rather than a copy captured at some earlier point.
pub struct RomTransportPump {
    requests: channel::UnboundedReceiver<BytesRequest>,
}

/// Builds a connected pair. Spawn the pump on the Dioxus executor and give the
/// transport to the fetch worker.
pub fn channel_pair() -> (ApiRomTransport, RomTransportPump) {
    let (tx, rx) = channel::unbounded();
    (
        ApiRomTransport { requests: tx },
        RomTransportPump { requests: rx },
    )
}

impl RomTransportPump {
    /// Serves requests until every transport clone is dropped.
    ///
    /// Deliberately serial: the cache issues one range at a time from a single
    /// fetch thread, so a concurrent pump would add ordering to reason about
    /// and no throughput. A range request awaits here, so the executor stays
    /// free for the rest of the UI while an 8 MiB chunk is in flight.
    pub async fn run(mut self, client: ApiClient) {
        while let Some(request) = self.requests.next().await {
            let result = match request.range {
                Some((start, end)) => client.fetch_rom_range(&request.rom_id, start, end).await,
                None => client.fetch_rom(&request.rom_id).await,
            };
            // A dropped receiver means the fetch thread gave up first — its
            // own error is already on its way to the UI, so this one is not
            // worth reporting twice.
            let _ = request.reply.send(result);
        }
    }
}

impl ApiRomTransport {
    fn request(&self, rom_id: &str, range: Option<(u64, u64)>) -> TransportResult<Vec<u8>> {
        let (reply_tx, reply_rx) = blocking::channel();
        self.requests
            .unbounded_send(BytesRequest {
                rom_id: rom_id.to_string(),
                range,
                reply: reply_tx,
            })
            .map_err(|_| Box::new(TransportClosed) as Box<dyn std::error::Error + Send + Sync>)?;

        // Blocks this thread only. `recv` returns `Err` when the pump dropped
        // the sender without answering, which is the same "no answer is
        // coming" condition as a closed request channel.
        match reply_rx.recv() {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(err)) => Err(Box::new(err)),
            Err(_) => Err(Box::new(TransportClosed)),
        }
    }
}

impl RomTransport for ApiRomTransport {
    fn fetch_range(&self, rom: &RomRequest, start: u64, end: u64) -> TransportResult<Vec<u8>> {
        self.request(&rom.rom_id, Some((start, end)))
    }

    /// Overridden rather than left to the default single-range request: the
    /// whole-file endpoint needs no `Range` header, and this is the path every
    /// cartridge takes.
    fn fetch_all(&self, rom: &RomRequest) -> TransportResult<Vec<u8>> {
        if rom.size_bytes == 0 {
            return Ok(Vec::new());
        }
        self.request(&rom.rom_id, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fetch thread must not park forever when the page it belonged to is
    /// gone. Dropping the pump has to surface as an error on the next request.
    #[test]
    fn a_request_with_no_pump_fails_instead_of_hanging() {
        let (transport, pump) = channel_pair();
        drop(pump);

        let request = RomRequest::new(
            "11111111-1111-1111-1111-111111111111",
            "a".repeat(64),
            16,
            "game.sfc",
        );
        let err = transport.fetch_range(&request, 0, 15).unwrap_err();
        assert!(err.downcast_ref::<TransportClosed>().is_some());
    }

    /// A zero-length image is a server bookkeeping oddity, not a reason to
    /// issue a `bytes=0--1` range that no server can answer.
    #[test]
    fn an_empty_image_needs_no_request_at_all() {
        let (transport, pump) = channel_pair();
        drop(pump);

        let request = RomRequest::new(
            "11111111-1111-1111-1111-111111111111",
            "a".repeat(64),
            0,
            "game.sfc",
        );
        assert!(transport.fetch_all(&request).unwrap().is_empty());
    }
}
