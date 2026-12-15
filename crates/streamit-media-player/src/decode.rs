//! The demux/decode/AV-sync loop: one call to [`run`] per [`crate::Player`],
//! executed entirely on its own background thread. This is the actual
//! "player" logic — everything ffmpeg-next hands back (packets, frames) is
//! driven by our own Rust control flow here, not by mpv's or VLC's.

use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender as ReadySender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use ffmpeg_next as ffmpeg;
use ffmpeg::format::context::Input;
use ffmpeg::format::Pixel;
use ffmpeg::media::Type as MediaType;
use ffmpeg::software::resampling::Context as ResampleContext;
use ffmpeg::software::scaling::{Context as ScaleContext, Flags as ScaleFlags};
use ffmpeg::util::channel_layout::ChannelLayout;
use ffmpeg::util::format::sample::{Sample as SampleFormat, Type as SampleType};
use ffmpeg::util::frame::{Audio as AudioFrame, Video as VideoFrame};
use ffmpeg::codec::decoder::{Decoder, Subtitle as SubtitleDecoder, Video as VideoDecoder};
use ffmpeg::codec::subtitle::{Rect as SubtitleRect, Subtitle as SubtitleData};

use crate::audio::AudioOutput;
use crate::{Chapter, Command, SessionInfo, SharedState, TrackInfo, TrackKind, VideoFrame as OutFrame};

#[derive(Debug, thiserror::Error)]
pub enum PlayerError {
    #[error("ffmpeg error: {0}")]
    Ffmpeg(#[from] ffmpeg::Error),
    #[error("{0}")]
    Other(String),
}

const AV_TIME_BASE_Q_DEN: f64 = 1_000_000.0;

pub fn run(
    source: crate::Source,
    commands: Receiver<Command>,
    state: Arc<SharedState>,
    ready: ReadySender<Result<SessionInfo, PlayerError>>,
) {
    match run_inner(source, &commands, &state, &ready) {
        Ok(()) => {}
        Err(err) => {
            // `run_inner` only reaches here for errors that happen *after*
            // it already signaled `ready`, i.e. mid-playback failures
            // (network drop, decoder error) rather than open failures —
            // open failures are sent through `ready` directly and this
            // function returns from inside `run_inner` before reaching
            // here. Nothing left to notify but the log.
            eprintln!("streamit: playback stopped: {err}");
        }
    }
    state.ended.store(true, Ordering::Relaxed);
}

fn run_inner(
    source: crate::Source,
    commands: &Receiver<Command>,
    state: &Arc<SharedState>,
    ready: &ReadySender<Result<SessionInfo, PlayerError>>,
) -> Result<(), PlayerError> {
    if let Err(err) = ffmpeg::init() {
        let err = PlayerError::Ffmpeg(err);
        let _ = ready.send(Err(clone_player_error(&err)));
        return Err(err);
    }

    let opened = match source {
        crate::Source::Url { url, http_headers } => {
            let mut options = ffmpeg::Dictionary::new();
            if let Some(headers) = &http_headers {
                // libavformat's HTTP protocol wants headers newline-terminated,
                // one per line — matches the wasm32 player's single
                // `Authorization: Bearer <token>` header, extended here in case a
                // future caller ever needs to pass more than one.
                let mut value = headers.clone();
                if !value.ends_with("\r\n") {
                    value.push_str("\r\n");
                }
                options.set("headers", &value);
            }
            // Let libavformat retry transient network hiccups instead of failing
            // the whole session on one dropped packet — a home LAN/Wi-Fi stream is
            // exactly the kind of link this matters for.
            options.set("reconnect", "1");
            options.set("reconnect_streamed", "1");
            options.set("reconnect_delay_max", "5");
            ffmpeg::format::input_with_dictionary(&url, options)
        }
        // StreamIt reads the bytes (e.g. over HTTP/3) and FFmpeg demuxes
        // them through a custom AVIOContext.
        crate::Source::Stream { stream, name } => ffmpeg::format::context::StreamIo::from_read_seek(stream)
            .and_then(|io| ffmpeg::format::input_from_stream(io, Some(&name), None)),
    };

    let mut ictx = match opened {
        Ok(ictx) => ictx,
        Err(err) => {
            let err = PlayerError::Ffmpeg(err);
            let _ = ready.send(Err(clone_player_error(&err)));
            return Err(err);
        }
    };

    // Built once here rather than on demand — `Player::tracks`/`chapters`
    // just clone these fixed `Vec`s, no re-walking libavformat's stream/
    // chapter arrays (or holding a lock on them) from the UI thread.
    let tracks: Vec<TrackInfo> = ictx
        .streams()
        .filter_map(|stream| {
            let kind = match stream.parameters().medium() {
                MediaType::Video => TrackKind::Video,
                MediaType::Audio => TrackKind::Audio,
                MediaType::Subtitle => TrackKind::Subtitle,
                _ => return None,
            };
            Some(TrackInfo {
                index: stream.index(),
                kind,
                language: stream.metadata().get("language").map(str::to_string),
                codec_name: stream.parameters().id().name().to_string(),
            })
        })
        .collect();

    let chapters: Vec<Chapter> = ictx
        .chapters()
        .enumerate()
        .map(|(i, chapter)| {
            let tb = chapter.time_base();
            Chapter {
                title: chapter
                    .metadata()
                    .get("title")
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Chapter {}", i + 1)),
                start_secs: chapter.start() as f64 * tb.numerator() as f64 / tb.denominator() as f64,
            }
        })
        .collect();

    let video_stream_index = ictx.streams().best(MediaType::Video).map(|s| s.index());
    let mut audio_stream_index = ictx.streams().best(MediaType::Audio).map(|s| s.index());
    // Subtitles are opt-in — no track is auto-selected the way best-video/
    // best-audio are, matching mpv/VLC's "subtitles off by default" norm.
    let mut subtitle_stream_index: Option<usize> = None;

    if video_stream_index.is_none() && audio_stream_index.is_none() {
        let err = PlayerError::Other("no playable video or audio stream in this file".into());
        let _ = ready.send(Err(clone_player_error(&err)));
        return Err(err);
    }

    let video_time_base = video_stream_index.map(|idx| ictx.stream(idx).unwrap().time_base());
    // Audio frames are pushed to the output ring buffer continuously rather
    // than PTS-scheduled (see this module's AV-sync doc comment), so unlike
    // `video_time_base` this is never actually read — kept only as a
    // reminder of where per-sample audio timing would hook in if the sync
    // model ever needs it.
    let _audio_time_base = audio_stream_index.map(|idx| ictx.stream(idx).unwrap().time_base());

    let mut video_decoder = match video_stream_index {
        Some(idx) => match open_video_decoder(&ictx, idx) {
            Ok(dec) => Some(dec),
            Err(err) => {
                eprintln!("streamit: video decoder init failed, continuing audio-only: {err}");
                None
            }
        },
        None => None,
    };

    let mut audio_decoder = match audio_stream_index {
        Some(idx) => {
            let params = ictx.stream(idx).unwrap().parameters();
            match ffmpeg::codec::context::Context::from_parameters(params)
                .and_then(|ctx| ctx.decoder().audio())
            {
                Ok(dec) => Some(dec),
                Err(err) => {
                    eprintln!("streamit: audio decoder init failed, continuing video-only: {err}");
                    None
                }
            }
        }
        None => None,
    };

    if video_decoder.is_none() && audio_decoder.is_none() {
        let err = PlayerError::Other("neither the video nor audio stream could be decoded".into());
        let _ = ready.send(Err(clone_player_error(&err)));
        return Err(err);
    }

    let duration_secs = if ictx.duration() > 0 {
        ictx.duration() as f64 / AV_TIME_BASE_Q_DEN
    } else {
        0.0
    };
    state.set_duration(duration_secs);

    // Deliberately NOT built here from `dec.format()` the way the software-
    // only first pass did: `get_format` (see `negotiate_hw_pixel_format`)
    // only runs once decoding actually starts, so a decoder opened with
    // D3D11VA still reports its pre-negotiation software pixel format at
    // this point — building the scaler now would size it for a format
    // frames never actually arrive in. Built lazily on the first frame
    // instead, and rebuilt whenever the incoming format/size changes.
    let mut scaler: Option<ScaleContext> = None;
    let mut scaler_source: Option<(Pixel, u32, u32)> = None;
    let video_width = video_decoder.as_ref().map(|d| d.width()).unwrap_or(0);
    let video_height = video_decoder.as_ref().map(|d| d.height()).unwrap_or(0);

    let mut audio_output = if let Some(dec) = &audio_decoder {
        AudioOutput::open(dec.rate(), dec.channels().max(1) as u16).ok()
    } else {
        None
    };
    let mut resampler = match (&audio_decoder, &audio_output) {
        (Some(dec), Some(out)) => ResampleContext::get(
            dec.format(),
            dec.channel_layout(),
            dec.rate(),
            SampleFormat::F32(SampleType::Packed),
            ChannelLayout::default(out.channels as i32),
            out.sample_rate,
        )
        .ok(),
        _ => None,
    };

    // No stream is ever auto-selected for subtitles (see above), so there's
    // nothing to open here — `subtitle_decoder` only exists once a
    // `SelectSubtitleTrack` command arrives.
    let mut subtitle_decoder: Option<SubtitleDecoder> = None;

    // Everything above this line is "can we open and start decoding at
    // all" — succeeded, so the caller's blocking `Player::open` can return
    // now. Everything below is the steady-state playback loop.
    let _ = ready.send(Ok(SessionInfo { tracks, chapters }));

    let mut paused = false;
    let mut left_eye_crop = false;
    let mut playback_start = Instant::now();
    let mut playback_offset_secs = 0.0f64;
    let mut video_frame = VideoFrame::empty();
    // Reused across every hwaccel frame as `av_hwframe_transfer_data`'s
    // system-memory destination — reusing the same buffer instead of a
    // fresh `VideoFrame::empty()` each time lets ffmpeg skip reallocating
    // once format/size settle after the first transfer.
    let mut hw_transfer_frame = VideoFrame::empty();
    let mut scaled_frame = VideoFrame::empty();
    let mut audio_frame = AudioFrame::empty();
    let mut resampled_frame = AudioFrame::empty();

    'outer: loop {
        // Drain every pending command before touching the next packet —
        // a seek/pause issued while we were mid-decode should take effect
        // immediately, not after whatever packet happened to be in flight.
        while let Ok(cmd) = commands.try_recv() {
            match cmd {
                Command::Stop => break 'outer,
                Command::SetPaused(p) => {
                    // Reanchor the wall-clock AV-sync baseline on resume —
                    // without this, every frame's target time (computed
                    // from `playback_start`, which the pause branch below
                    // never advances) would already be in the past by the
                    // whole pause duration the instant playback resumes,
                    // and the loop would race through however much content
                    // "should have" played during the pause with no
                    // throttling at all (silently dropping most of that
                    // audio past the ring buffer's ~1s capacity in
                    // `AudioOutput::push`) instead of resuming smoothly
                    // from exactly where it was frozen. Only needed on the
                    // paused-to-playing edge; pausing itself just stops the
                    // loop from advancing, nothing to reanchor yet.
                    if paused && !p {
                        playback_offset_secs = state.position();
                        playback_start = Instant::now();
                    }
                    paused = p;
                }
                Command::SetLeftEyeCrop(cropped) => left_eye_crop = cropped,
                Command::SeekAbsolute(secs) => {
                    let ts = (secs * AV_TIME_BASE_Q_DEN) as i64;
                    if ictx.seek(ts, i64::MIN..i64::MAX).is_ok() {
                        if let Some(dec) = &mut video_decoder {
                            dec.flush();
                        }
                        if let Some(dec) = &mut audio_decoder {
                            dec.flush();
                        }
                        if let Some(dec) = &mut subtitle_decoder {
                            dec.flush();
                        }
                        state.clear_subtitle_cue();
                        playback_offset_secs = secs.max(0.0);
                        playback_start = Instant::now();
                        state.set_position(playback_offset_secs);
                    }
                }
                Command::SelectAudioTrack(idx) => {
                    let is_audio =
                        ictx.stream(idx).map(|s| s.parameters().medium() == MediaType::Audio).unwrap_or(false);
                    if is_audio && Some(idx) != audio_stream_index {
                        match open_audio_decoder(&ictx, idx) {
                            Ok(dec) => {
                                if audio_output.is_none() {
                                    audio_output = AudioOutput::open(dec.rate(), dec.channels().max(1) as u16).ok();
                                }
                                resampler = audio_output.as_ref().and_then(|out| {
                                    ResampleContext::get(
                                        dec.format(),
                                        dec.channel_layout(),
                                        dec.rate(),
                                        SampleFormat::F32(SampleType::Packed),
                                        ChannelLayout::default(out.channels as i32),
                                        out.sample_rate,
                                    )
                                    .ok()
                                });
                                audio_decoder = Some(dec);
                                audio_stream_index = Some(idx);
                            }
                            Err(err) => eprintln!("streamit: couldn't switch to audio track {idx}: {err}"),
                        }
                    }
                }
                Command::SelectSubtitleTrack(None) => {
                    subtitle_decoder = None;
                    subtitle_stream_index = None;
                    state.clear_subtitle_cue();
                }
                Command::SelectSubtitleTrack(Some(idx)) => {
                    let is_subtitle =
                        ictx.stream(idx).map(|s| s.parameters().medium() == MediaType::Subtitle).unwrap_or(false);
                    if is_subtitle && Some(idx) != subtitle_stream_index {
                        match open_subtitle_decoder(&ictx, idx) {
                            Ok(dec) => {
                                subtitle_decoder = Some(dec);
                                subtitle_stream_index = Some(idx);
                                state.clear_subtitle_cue();
                            }
                            Err(err) => eprintln!("streamit: couldn't switch to subtitle track {idx}: {err}"),
                        }
                    }
                }
            }
        }

        if paused {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }

        let next_packet = ictx.packets().next();
        let Some((stream, packet)) = next_packet else {
            // End of stream: `send_eof` alone only tells the decoder no more
            // packets are coming — it does NOT hand back whatever it was
            // still holding onto for reordering (B-frames in particular
            // routinely leave a decoder a few frames behind what it's been
            // sent). Draining with the exact same receive_frame loop the
            // packet path uses below is required or the last several frames
            // of every file would be silently lost and playback would look
            // like it cuts off slightly early.
            if let Some(dec) = &mut video_decoder {
                let _ = dec.send_eof();
                while dec.receive_frame(&mut video_frame).is_ok() {
                    let source_frame = if is_d3d11_hw_format(video_frame.format()) {
                        match transfer_hw_frame(&video_frame, &mut hw_transfer_frame) {
                            Ok(()) => &hw_transfer_frame,
                            Err(err) => {
                                eprintln!("streamit: hwaccel frame readback failed, dropping frame: {err}");
                                continue;
                            }
                        }
                    } else {
                        &video_frame
                    };

                    let pts_secs = match (video_time_base, source_frame.pts()) {
                        (Some(tb), Some(pts)) => pts as f64 * tb.numerator() as f64 / tb.denominator() as f64,
                        _ => playback_offset_secs,
                    };

                    let target = playback_start + Duration::from_secs_f64((pts_secs - playback_offset_secs).max(0.0));
                    let now = Instant::now();
                    if target > now {
                        std::thread::sleep(target - now);
                    }

                    let source_key = (source_frame.format(), source_frame.width(), source_frame.height());
                    if scaler_source != Some(source_key) {
                        match ScaleContext::get(
                            source_key.0,
                            source_key.1,
                            source_key.2,
                            Pixel::BGRA,
                            video_width,
                            video_height,
                            ScaleFlags::BILINEAR,
                        ) {
                            Ok(ctx) => {
                                scaler = Some(ctx);
                                scaler_source = Some(source_key);
                            }
                            Err(err) => {
                                eprintln!("streamit: couldn't build video scaler for {:?}: {err}", source_key.0);
                                scaler = None;
                                scaler_source = None;
                            }
                        }
                    }

                    if let Some(scaler) = &mut scaler {
                        if let Ok(()) = scaler.run(source_frame, &mut scaled_frame) {
                            if let Some(out) = bgra_from_scaled(&scaled_frame, video_width, video_height, left_eye_crop) {
                                if let Ok(mut guard) = state.latest_frame.lock() {
                                    *guard = Some(out);
                                }
                            }
                        }
                    }
                    state.set_position(pts_secs);
                }
            }
            if let (Some(dec), Some(out)) = (&mut audio_decoder, &mut audio_output) {
                let _ = dec.send_eof();
                while dec.receive_frame(&mut audio_frame).is_ok() {
                    if let Some(resampler) = &mut resampler {
                        if resampler.run(&audio_frame, &mut resampled_frame).is_ok() {
                            let mut samples = interleaved_f32(&resampled_frame, out.channels as usize);
                            let volume = state.volume();
                            for sample in &mut samples {
                                *sample *= volume;
                            }
                            out.push(&samples);
                        }
                    }
                }
            }
            break;
        };

        if Some(stream.index()) == video_stream_index {
            if let Some(dec) = &mut video_decoder {
                if dec.send_packet(&packet).is_ok() {
                    while dec.receive_frame(&mut video_frame).is_ok() {
                        // A D3D11VA frame's `data`/`linesize` point at GPU
                        // memory (a texture handle, not pixel bytes) —
                        // `sws_scale` can't touch that directly, so read it
                        // back to system memory first. Software-decoded
                        // frames skip this and flow straight into the
                        // scaler exactly as before.
                        let source_frame = if is_d3d11_hw_format(video_frame.format()) {
                            match transfer_hw_frame(&video_frame, &mut hw_transfer_frame) {
                                Ok(()) => &hw_transfer_frame,
                                Err(err) => {
                                    eprintln!("streamit: hwaccel frame readback failed, dropping frame: {err}");
                                    continue;
                                }
                            }
                        } else {
                            &video_frame
                        };

                        let pts_secs = match (video_time_base, source_frame.pts()) {
                            (Some(tb), Some(pts)) => {
                                pts as f64 * tb.numerator() as f64 / tb.denominator() as f64
                            }
                            _ => playback_offset_secs,
                        };

                        // Hold this frame until real time catches up to its
                        // presentation timestamp — the wall-clock AV-sync
                        // this module's doc comment flags as a first-pass
                        // approach.
                        let target = playback_start + Duration::from_secs_f64((pts_secs - playback_offset_secs).max(0.0));
                        let now = Instant::now();
                        if target > now {
                            std::thread::sleep(target - now);
                        }

                        let source_key = (source_frame.format(), source_frame.width(), source_frame.height());
                        if scaler_source != Some(source_key) {
                            match ScaleContext::get(
                                source_key.0,
                                source_key.1,
                                source_key.2,
                                Pixel::BGRA,
                                video_width,
                                video_height,
                                ScaleFlags::BILINEAR,
                            ) {
                                Ok(ctx) => {
                                    scaler = Some(ctx);
                                    scaler_source = Some(source_key);
                                }
                                Err(err) => {
                                    eprintln!("streamit: couldn't build video scaler for {:?}: {err}", source_key.0);
                                    scaler = None;
                                    scaler_source = None;
                                }
                            }
                        }

                        if let Some(scaler) = &mut scaler {
                            if let Ok(()) = scaler.run(source_frame, &mut scaled_frame) {
                                if let Some(out) = bgra_from_scaled(&scaled_frame, video_width, video_height, left_eye_crop) {
                                    if let Ok(mut guard) = state.latest_frame.lock() {
                                        *guard = Some(out);
                                    }
                                }
                            }
                        }
                        state.set_position(pts_secs);
                    }
                }
            }
        } else if Some(stream.index()) == audio_stream_index {
            if let (Some(dec), Some(out)) = (&mut audio_decoder, &mut audio_output) {
                if dec.send_packet(&packet).is_ok() {
                    while dec.receive_frame(&mut audio_frame).is_ok() {
                        if let Some(resampler) = &mut resampler {
                            if resampler.run(&audio_frame, &mut resampled_frame).is_ok() {
                                let mut samples = interleaved_f32(&resampled_frame, out.channels as usize);
                                let volume = state.volume();
                                for sample in &mut samples {
                                    *sample *= volume;
                                }
                                out.push(&samples);
                            }
                        }
                    }
                }
            }
        } else if Some(stream.index()) == subtitle_stream_index {
            if let Some(dec) = &mut subtitle_decoder {
                // Subtitle decoding isn't the send_packet/receive_frame
                // streaming shape video/audio use — `avcodec_decode_subtitle2`
                // is synchronous, one packet in, at most one `Subtitle` out.
                let mut cue = SubtitleData::new();
                match dec.decode(&packet, &mut cue) {
                    Ok(true) => {
                        if let Some(text) = subtitle_cue_text(&cue) {
                            // `AVSubtitle::pts` is already in AV_TIME_BASE
                            // units (unlike a raw packet pts, which would
                            // need the stream's own time base); start/end
                            // display time are ms offsets from that pts.
                            let base_secs =
                                cue.pts().map(|pts| pts as f64 / AV_TIME_BASE_Q_DEN).unwrap_or_else(|| state.position());
                            state.set_subtitle_cue(text, base_secs + cue.end() as f64 / 1000.0);
                        }
                        // `ffmpeg-next` 7.1's `Subtitle` wrapper never calls
                        // `avsubtitle_free` (no `Drop` impl), so an
                        // AVSubtitle with allocated rects would otherwise
                        // leak every time one is decoded.
                        unsafe {
                            ffmpeg::ffi::avsubtitle_free(cue.as_mut_ptr());
                        }
                    }
                    Ok(false) => {}
                    Err(err) => eprintln!("streamit: subtitle decode error: {err}"),
                }
            }
        }
    }

    Ok(())
}

/// Copies a BGRA-scaled frame's plane 0 into a tightly packed buffer
/// (ffmpeg pads row stride for alignment; our GDI presenter wants rows
/// packed with no gaps), optionally cropping to the left half for SBS/HSBS
/// "2D (left eye)" mode.
fn bgra_from_scaled(frame: &VideoFrame, width: u32, height: u32, left_eye_crop: bool) -> Option<OutFrame> {
    if width == 0 || height == 0 {
        return None;
    }
    let stride = frame.stride(0);
    let data = frame.data(0);

    let out_width = if left_eye_crop { width / 2 } else { width };
    let row_bytes = out_width as usize * 4;
    let mut out = vec![0u8; row_bytes * height as usize];

    for y in 0..height as usize {
        let src_row_start = y * stride;
        let Some(src_row) = data.get(src_row_start..src_row_start + row_bytes) else {
            break;
        };
        let dst_row_start = y * row_bytes;
        out[dst_row_start..dst_row_start + row_bytes].copy_from_slice(src_row);
    }

    Some(OutFrame { width: out_width, height, bgra: Arc::from(out) })
}

/// Extracts plane 0 of an F32-packed resampled audio frame as an
/// interleaved `Vec<f32>` of exactly `frame.samples() * channels` values.
fn interleaved_f32(frame: &AudioFrame, channels: usize) -> Vec<f32> {
    let bytes = frame.data(0);
    let sample_count = frame.samples() * channels;
    let mut out = Vec::with_capacity(sample_count);
    for chunk in bytes.chunks_exact(4).take(sample_count) {
        out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    out
}

fn clone_player_error(err: &PlayerError) -> PlayerError {
    PlayerError::Other(err.to_string())
}

/// Opens a fresh decoder for `stream_index`, independent of whichever
/// audio decoder (if any) is currently active — used both for the initial
/// best-audio pick and for [`Command::SelectAudioTrack`], which needs the
/// old and new decoder to never be alive at once (`&ictx` is enough since
/// nothing here mutates the input, unlike `ictx.seek`).
fn open_audio_decoder(ictx: &Input, stream_index: usize) -> Result<ffmpeg::codec::decoder::Audio, ffmpeg::Error> {
    let params = ictx.stream(stream_index).ok_or(ffmpeg::Error::StreamNotFound)?.parameters();
    ffmpeg::codec::context::Context::from_parameters(params).and_then(|ctx| ctx.decoder().audio())
}

fn open_subtitle_decoder(ictx: &Input, stream_index: usize) -> Result<SubtitleDecoder, ffmpeg::Error> {
    let params = ictx.stream(stream_index).ok_or(ffmpeg::Error::StreamNotFound)?.parameters();
    ffmpeg::codec::context::Context::from_parameters(params).and_then(|ctx| ctx.decoder().subtitle())
}

/// This app only ships for Windows today, so D3D11VA is the one hwaccel
/// backend that matters here — no VAAPI/VideoToolbox/NVDEC negotiation.
const D3D11VA_DEVICE_TYPE: ffmpeg::ffi::AVHWDeviceType = ffmpeg::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA;
/// **Two** distinct opaque pixel-format tags cover D3D11 hwaccel output,
/// not one — real bug fixed here, confirmed via live stderr on real
/// hardware, not theoretical: `AV_PIX_FMT_D3D11VA_VLD` is the legacy tag
/// (texture + array-slice pair addressed the old way); `AV_PIX_FMT_D3D11`
/// is the newer one FFmpeg's D3D11 hwaccel path added later and which this
/// machine's actual GPU/driver/FFmpeg-build combination negotiates instead.
/// Checking/accepting only `D3D11VA_VLD` meant `negotiate_hw_pixel_format`
/// never explicitly chose either (falling through to "first offered
/// format," which happened to still be a hw format) and — the actual video-
/// killing bug — the decode loop's own `frame.format() == D3D11VA_PIX_FMT`
/// gate for triggering the GPU->CPU readback was simply false for every
/// frame, so `transfer_hw_frame` never ran at all: every frame reached
/// `sws_scale` still tagged with its opaque GPU format, which
/// unconditionally rejects it ("d3d11 is not supported as input pixel
/// format") — the direct cause of "audio plays, no video, ever." Both tags
/// go through the exact same `av_hwframe_transfer_data` GPU readback path,
/// so treating them identically everywhere below is correct, not a
/// workaround for one at the expense of the other.
const D3D11VA_PIX_FMT: ffmpeg::ffi::AVPixelFormat = ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_D3D11VA_VLD;
const D3D11_PIX_FMT: ffmpeg::ffi::AVPixelFormat = ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_D3D11;

/// `true` for either D3D11 hwaccel pixel-format tag (see the doc comment on
/// [`D3D11VA_PIX_FMT`]/[`D3D11_PIX_FMT`] above) — frames in either format
/// hold a GPU texture handle, not real pixel bytes, and must go through
/// [`transfer_hw_frame`] before anything (the scaler, in particular) can
/// touch them.
fn is_d3d11_hw_format(format: Pixel) -> bool {
    format == Pixel::D3D11VA_VLD || format == Pixel::D3D11
}

/// Opens the video decoder for `stream_index`, attempting D3D11VA
/// hardware-accelerated decode first and transparently falling back to
/// plain software decode if the codec has no D3D11VA config, the GPU/driver
/// can't produce a D3D11 device, or anything else about hwaccel setup goes
/// wrong — some codecs/GPUs simply don't support it, and that must never be
/// fatal to playback the way it would be if this just propagated the error.
fn open_video_decoder(ictx: &Input, stream_index: usize) -> Result<VideoDecoder, ffmpeg::Error> {
    let params = ictx.stream(stream_index).ok_or(ffmpeg::Error::StreamNotFound)?.parameters();
    let context = ffmpeg::codec::context::Context::from_parameters(params)?;
    let mut decoder = context.decoder();

    let codec = ffmpeg::codec::decoder::find(decoder.id());
    let hw_capable = codec.is_some_and(|c| unsafe { d3d11va_supported(&c) });

    if hw_capable {
        if let Err(err) = unsafe { attach_d3d11va(&mut decoder) } {
            eprintln!("streamit: D3D11VA device setup failed, falling back to software decode: {err}");
        }
    }

    match codec {
        Some(codec) => decoder.open_as(codec).and_then(|o| o.video()),
        None => decoder.video(),
    }
}

/// Walks a decoder's hardware-config list (`avcodec_get_hw_config` — not
/// wrapped by `ffmpeg-next`, so this drops to the raw `ffmpeg-sys-next`
/// binding directly) looking for a D3D11VA entry reachable through
/// `AVCodecContext::hw_device_ctx` specifically (`..._METHOD_HW_DEVICE_CTX`)
/// — some configs only support the lower-level hw_frames_ctx/ad-hoc setup
/// paths this code doesn't implement, and attaching a device for those
/// would silently do nothing.
unsafe fn d3d11va_supported(codec: &ffmpeg::Codec) -> bool {
    let mut i = 0;
    loop {
        let config = ffmpeg::ffi::avcodec_get_hw_config(codec.as_ptr(), i);
        if config.is_null() {
            return false;
        }
        let config = &*config;
        if config.device_type == D3D11VA_DEVICE_TYPE
            && (config.methods & ffmpeg::ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32) != 0
        {
            return true;
        }
        i += 1;
    }
}

/// Creates a D3D11VA hw device and wires it into `decoder`'s underlying
/// `AVCodecContext` *before* it's opened — `hw_device_ctx` has to be set
/// prior to `avcodec_open2` for `negotiate_hw_pixel_format` to ever see a
/// hardware pixel format in its candidate list. Ownership of the device
/// buffer passes straight to the codec context (no extra `av_buffer_ref`);
/// `avcodec_free_context` releases it when the returned decoder is dropped.
unsafe fn attach_d3d11va(decoder: &mut Decoder) -> Result<(), ffmpeg::Error> {
    let mut device_ctx: *mut ffmpeg::ffi::AVBufferRef = std::ptr::null_mut();
    let ret = ffmpeg::ffi::av_hwdevice_ctx_create(
        &mut device_ctx,
        D3D11VA_DEVICE_TYPE,
        std::ptr::null(),
        std::ptr::null_mut(),
        0,
    );
    if ret < 0 {
        return Err(ffmpeg::Error::from(ret));
    }

    let ctx_ptr = decoder.as_mut_ptr();
    (*ctx_ptr).hw_device_ctx = device_ctx;
    (*ctx_ptr).get_format = Some(negotiate_hw_pixel_format);
    Ok(())
}

/// `AVCodecContext::get_format` callback: FFmpeg calls this once it knows
/// which pixel formats it could hand back for the stream that's actually
/// playing (hwaccel format first, software fallbacks after) and lets us
/// pick. Since `hw_device_ctx` is only ever set by [`attach_d3d11va`], the
/// answer is always "take the hardware one if it's offered." If it isn't
/// (codec-level hw config existing doesn't guarantee every stream in the
/// file negotiates it — e.g. an unsupported profile), returning the first
/// offered format instead of `AV_PIX_FMT_NONE` keeps decode going in
/// software rather than failing the whole codec open.
unsafe extern "C" fn negotiate_hw_pixel_format(
    _ctx: *mut ffmpeg::ffi::AVCodecContext,
    formats: *const ffmpeg::ffi::AVPixelFormat,
) -> ffmpeg::ffi::AVPixelFormat {
    let mut p = formats;
    while !p.is_null() && *p != ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_NONE {
        // Accept either D3D11 hwaccel tag FFmpeg might offer (see
        // `D3D11VA_PIX_FMT`/`D3D11_PIX_FMT`'s doc comment) — which one
        // actually gets offered depends on the codec/driver/FFmpeg-build
        // combination, and both are handled identically everywhere else.
        if *p == D3D11VA_PIX_FMT || *p == D3D11_PIX_FMT {
            return *p;
        }
        p = p.add(1);
    }
    if formats.is_null() {
        ffmpeg::ffi::AVPixelFormat::AV_PIX_FMT_NONE
    } else {
        *formats
    }
}

/// Reads a D3D11VA-decoded frame back from GPU memory into `sw_frame` —
/// the `av_hwframe_transfer_data` equivalent of a GPU->CPU readback.
///
/// **Real bug fixed here, not theoretical:** `sw_frame` is reused across
/// every call (see its own comment at the declaration site) so ffmpeg can
/// skip reallocating once format/size settle — but `av_hwframe_transfer_data`
/// only *auto-negotiates* a system-memory output format when `dst->format`
/// is `AV_PIX_FMT_NONE` going in; if it's already set to something (which it
/// is, after the very first successful transfer leaves it holding the
/// negotiated format from last time — or, before that, whatever
/// `VideoFrame::empty()`'s zero-initialized `AVFrame` happens to contain,
/// which is `0`/`AV_PIX_FMT_YUV420P`, not `-1`/`NONE`), ffmpeg either
/// transfers into a mismatched format or leaves the destination effectively
/// untouched depending on internal state — in practice this showed up as
/// `sw_frame` still reporting the *source* `D3D11VA_VLD` format afterward,
/// so every frame fed the scaler an opaque GPU handle it flatly can't
/// scale (`sws_getContext` failing with "d3d11 is not supported as input
/// pixel format" on literally every single frame — no video ever decoded).
/// `av_frame_unref` first, every call, forces a clean `NONE`/`0`/`0`
/// format/width/height so the auto-negotiation path always actually runs.
/// This is also what FFmpeg's own `hw_decode.c` example does before each
/// transfer, for exactly this reason.
fn transfer_hw_frame(hw_frame: &VideoFrame, sw_frame: &mut VideoFrame) -> Result<(), ffmpeg::Error> {
    unsafe {
        ffmpeg::ffi::av_frame_unref(sw_frame.as_mut_ptr());
        match ffmpeg::ffi::av_hwframe_transfer_data(sw_frame.as_mut_ptr(), hw_frame.as_ptr(), 0) {
            0 => {
                sw_frame.set_pts(hw_frame.pts());
                Ok(())
            }
            e => Err(ffmpeg::Error::from(e)),
        }
    }
}

/// Plain text for a decoded subtitle cue, concatenating every rect (a cue
/// can have more than one, e.g. two speakers on screen at once) and
/// stripping ASS/SSA styling — this doesn't attempt to be a full ASS
/// renderer, just readable text.
fn subtitle_cue_text(cue: &SubtitleData) -> Option<String> {
    let mut text = String::new();
    for rect in cue.rects() {
        let piece = match rect {
            SubtitleRect::Text(t) => Some(t.get().to_string()),
            SubtitleRect::Ass(a) => Some(strip_ass_line(a.get())),
            SubtitleRect::Bitmap(_) | SubtitleRect::None(_) => None,
        };
        if let Some(piece) = piece {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&piece);
        }
    }
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// libavcodec hands ASS/SSA rects back as the raw Dialogue payload —
/// `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text` — with
/// the actual text as the trailing field. `splitn` keeps commas that are
/// part of the text itself intact instead of splitting on every comma.
fn strip_ass_line(raw: &str) -> String {
    let text_field = raw.splitn(9, ',').last().unwrap_or(raw);
    strip_override_tags(text_field)
}

/// Drops `{...}` ASS override blocks (font/color/position tags) and turns
/// `\N`/`\n` hard line breaks into spaces — a plain non-regex strip, not a
/// full ASS tag parser.
fn strip_override_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0u32;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            '\\' if depth == 0 && matches!(chars.peek(), Some('N') | Some('n')) => {
                chars.next();
                out.push(' ');
            }
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}
