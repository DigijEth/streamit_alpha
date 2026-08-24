//! cpal-backed audio output: a small ring buffer the decode thread pushes
//! resampled interleaved f32 samples into, drained in real time by cpal's
//! output callback. Pure Rust I/O (cpal binds WASAPI/CoreAudio/ALSA
//! directly) — the only FFI in this crate is `ffmpeg-next`, for the actual
//! codec math.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::traits::{Consumer, Producer, Split};
use ringbuf::HeapRb;

pub struct AudioOutput {
    #[allow(dead_code)] // kept alive for its Drop (stops the stream); never read otherwise
    stream: cpal::Stream,
    producer: ringbuf::HeapProd<f32>,
    pub sample_rate: u32,
    pub channels: u16,
}

impl AudioOutput {
    /// Opens the default output device as close as it'll go to
    /// `preferred_rate`/`preferred_channels` — the resampler in
    /// `decode.rs` targets whatever this actually opens at, so the file's
    /// native rate/channel count never has to match the device's.
    pub fn open(preferred_rate: u32, preferred_channels: u16) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "no default audio output device".to_string())?;

        let supported = device
            .default_output_config()
            .map_err(|err| format!("couldn't query default audio output config: {err}"))?;
        // Request the file's own rate directly — cpal/the platform audio
        // API generally accepts any reasonable rate for a fresh stream
        // (unlike a fixed hardware format), and `decode.rs` treats an
        // `Err` here as "fall back to video-only" rather than a hard
        // failure, so there's no need to hedge with the device's default
        // rate first.
        let sample_rate = if preferred_rate > 0 { preferred_rate } else { supported.sample_rate().0 };
        let channels = preferred_channels.min(supported.channels()).max(1);

        let config = cpal::StreamConfig {
            channels,
            sample_rate: cpal::SampleRate(sample_rate),
            buffer_size: cpal::BufferSize::Default,
        };

        // ~1 second of headroom at the negotiated rate — generous on
        // purpose since the decode thread's push cadence isn't real-time
        // scheduled the way this callback is.
        let capacity = (sample_rate as usize * channels as usize).max(4096);
        let ring = HeapRb::<f32>::new(capacity);
        let (producer, mut consumer) = ring.split();

        let stream = device
            .build_output_stream(
                &config,
                move |output: &mut [f32], _| {
                    let filled = consumer.pop_slice(output);
                    for sample in &mut output[filled..] {
                        *sample = 0.0;
                    }
                },
                |err| eprintln!("streamit: audio output stream error: {err}"),
                None,
            )
            .map_err(|err| format!("couldn't build audio output stream: {err}"))?;
        stream
            .play()
            .map_err(|err| format!("couldn't start audio output stream: {err}"))?;

        Ok(Self { stream, producer, sample_rate, channels })
    }

    /// Pushes interleaved f32 samples already resampled to this output's
    /// `sample_rate`/`channels`. Drops whatever doesn't fit rather than
    /// blocking the decode thread — a full ring means playback is already
    /// running about a second ahead of real time, which only happens right
    /// after a seek, and dropping the excess is the right call there.
    pub fn push(&mut self, samples: &[f32]) {
        let _ = self.producer.push_slice(samples);
    }
}
