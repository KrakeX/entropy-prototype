//! Captura de audio del micrófono usando cpal.
//! El audio capturado se envía al codec Opus para compresión antes de transmitir.
//!
//! Design.md D1: MUST use `Host::default_input_device()` only — never open a
//! device by iterating `devices()` and matching an `hw:X,Y`-style ALSA name.
//! On Linux, PulseAudio and PipeWire each install an ALSA client plugin that
//! owns the PCM literally named `"default"`; an ALSA-native client opening
//! `default_input_device()` transparently routes through whichever sound
//! server owns it. Opening a raw `hw:` device bypasses that plugin and can
//! take exclusive control of the card.
//!
//! Design.md D5: `cpal::Stream` is not `Send` at the pinned cpal 0.15.3 (no
//! `impl Send for Stream` anywhere in the crate — only `unsafe impl Sync for
//! StreamInner` in the ALSA host). The device and the stream are therefore
//! constructed, held, and dropped entirely on their own `std::thread`;
//! nothing `!Send` ever crosses an `.await`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::HeapProd;
use ringbuf::traits::Producer;

/// Target sample rate, fixed per design.md D3 (matches `codec.rs`'s Opus
/// rate — `SAMPLE_RATE_HZ`).
const TARGET_SAMPLE_RATE: cpal::SampleRate = cpal::SampleRate(48_000);

/// How often the capture thread checks the stop flag while parked. Bounds
/// teardown latency without a busy-spin or requiring an explicit
/// `Thread::unpark()` call from `stop()`.
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Pure D3 negotiation: picks the f32 config with the fewest channels among
/// those whose range covers `TARGET_SAMPLE_RATE`. No I/O — testable without
/// real hardware. Uses `try_with_sample_rate` (never the panicking
/// `with_sample_rate`) so an unsupported rate degrades to `None` instead of
/// panicking or constructing a mismatched config (design.md D3's whole
/// point).
fn negotiate_input_config(
    configs: impl Iterator<Item = cpal::SupportedStreamConfigRange>,
) -> Option<cpal::SupportedStreamConfig> {
    configs
        .filter(|range| range.sample_format() == cpal::SampleFormat::F32)
        .filter_map(|range| range.try_with_sample_rate(TARGET_SAMPLE_RATE))
        .min_by_key(|config| config.channels())
}

/// Pure downmix, writing into `out` in place. `out.clear()` truncates
/// length but keeps its allocated capacity, so once `out` has warmed up to
/// the stream's steady-state buffer size this performs NO heap allocation
/// on subsequent calls — required for the RT-Safe Capture Callback (the
/// callback must not allocate). Averages across ALL input channels — never
/// "take channel 0" (design.md D2: several USB headsets put the mic on
/// channel 1). Mono input (`channels <= 1`) is copied through unchanged.
/// Any trailing samples that do not form a complete channel-aligned frame
/// are dropped.
fn downmix_to_mono_into(data: &[f32], channels: usize, out: &mut Vec<f32>) {
    out.clear();
    if channels <= 1 {
        out.extend_from_slice(data);
        return;
    }
    out.extend(
        data.chunks_exact(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32),
    );
}

/// Spawns the cpal input stream on its own thread (design.md D1/D5) and
/// wires its callback to downmix (design.md D2) and `push_slice` into
/// `producer` — a non-blocking, wait-free handoff with no lock, allocation,
/// or waker inside the callback. Blocks the CALLING thread (via a readiness
/// channel) until the stream has either started successfully or failed to
/// start, so `VoiceSession::start()` can propagate a real startup error
/// instead of racing an unobservable background failure (design.md D5:
/// "partial-start cleanup — any failure drops everything already opened").
#[allow(dead_code)]
pub fn spawn_capture_thread(
    mut producer: HeapProd<f32>,
    stop: Arc<AtomicBool>,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<anyhow::Result<()>>();

    let handle = std::thread::spawn(move || {
        let build_result = (|| -> anyhow::Result<cpal::Stream> {
            let host = cpal::default_host();
            let device = host.default_input_device().context(
                "no default input device (design.md D1: default_input_device() only)",
            )?;
            let supported = negotiate_input_config(
                device
                    .supported_input_configs()
                    .context("failed to query supported input configs")?,
            )
            .context("input device has no f32 config supporting 48 kHz")?;
            let channels = supported.channels() as usize;
            let config = supported.config();
            // Pre-reserved once, outside the callback, and reused every
            // call via `downmix_to_mono_into`'s `clear()` (capacity kept):
            // steady-state callback invocations perform NO heap allocation.
            let mut mono_scratch: Vec<f32> = Vec::with_capacity(4096);

            let stream = device.build_input_stream(
                &config,
                move |data: &[f32], _info: &cpal::InputCallbackInfo| {
                    // RT-safe callback (RT-Safe Capture Callback
                    // requirement, task 2.3): only a pure downmix into a
                    // pre-reserved scratch buffer, then a non-blocking
                    // wait-free push_slice, then return. No lock, no
                    // syscall, no waker, no blocking call.
                    downmix_to_mono_into(data, channels, &mut mono_scratch);
                    producer.push_slice(&mono_scratch);
                },
                |err| tracing::warn!(error = %err, "voice capture stream error"),
                None,
            )?;
            stream.play()?;
            Ok(stream)
        })();

        match build_result {
            Ok(stream) => {
                let _ = ready_tx.send(Ok(()));
                while !stop.load(Ordering::Relaxed) {
                    std::thread::park_timeout(STOP_POLL_INTERVAL);
                }
                drop(stream);
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
            }
        }
    });

    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(e)) => {
            let _ = handle.join();
            Err(e)
        }
        Err(_) => Err(anyhow::anyhow!(
            "capture thread startup timed out waiting for readiness signal"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_range(
        channels: cpal::ChannelCount,
        min_hz: u32,
        max_hz: u32,
        sample_format: cpal::SampleFormat,
    ) -> cpal::SupportedStreamConfigRange {
        cpal::SupportedStreamConfigRange::new(
            channels,
            cpal::SampleRate(min_hz),
            cpal::SampleRate(max_hz),
            cpal::SupportedBufferSize::Unknown,
            sample_format,
        )
    }

    /// Task 2.2 [Req: RT-Safe Capture Callback — config negotiation,
    /// design.md D3]. No configs available ⇒ `None`, never a panic.
    #[test]
    fn negotiate_input_config_none_when_no_configs() {
        let result = negotiate_input_config(std::iter::empty());
        assert_eq!(result, None);
    }

    /// Only non-f32 configs are offered ⇒ `None` (design.md D3 only accepts
    /// `SampleFormat::F32`).
    #[test]
    fn negotiate_input_config_none_when_no_f32_format() {
        let configs = vec![f32_range(2, 44_100, 48_000, cpal::SampleFormat::I16)];
        let result = negotiate_input_config(configs.into_iter());
        assert_eq!(result, None);
    }

    /// An f32 config whose range does not cover 48 kHz ⇒ `None` — proves
    /// `try_with_sample_rate` (never the panicking `with_sample_rate`) is
    /// used, since a real device could report an out-of-range rate.
    #[test]
    fn negotiate_input_config_none_when_rate_out_of_range() {
        let configs = vec![f32_range(1, 8_000, 44_100, cpal::SampleFormat::F32)];
        let result = negotiate_input_config(configs.into_iter());
        assert_eq!(result, None);
    }

    /// A single f32 config covering 48 kHz is selected with the negotiated
    /// rate and its own channel count.
    #[test]
    fn negotiate_input_config_selects_covering_f32_config() {
        let configs = vec![f32_range(1, 44_100, 48_000, cpal::SampleFormat::F32)];
        let result = negotiate_input_config(configs.into_iter())
            .expect("a covering f32 config must be selected");
        assert_eq!(result.sample_rate(), cpal::SampleRate(48_000));
        assert_eq!(result.channels(), 1);
        assert_eq!(result.sample_format(), cpal::SampleFormat::F32);
    }

    /// Triangulation: when several f32 configs cover 48 kHz, the one with
    /// the FEWEST channels wins (design.md D3: `.min_by_key(|c| c.channels())`).
    #[test]
    fn negotiate_input_config_prefers_fewest_channels() {
        let configs = vec![
            f32_range(2, 44_100, 48_000, cpal::SampleFormat::F32),
            f32_range(1, 44_100, 48_000, cpal::SampleFormat::F32),
            f32_range(6, 44_100, 48_000, cpal::SampleFormat::F32),
        ];
        let result = negotiate_input_config(configs.into_iter())
            .expect("at least one covering f32 config must be selected");
        assert_eq!(result.channels(), 1, "must prefer the mono config");
    }

    /// Task 2.2 [Req: RT-Safe Capture Callback — mono-average downmix,
    /// design.md D2]. Mono input (`channels == 1`) passes through unchanged.
    #[test]
    fn downmix_to_mono_passthrough_when_already_mono() {
        let data = [0.1, -0.2, 0.3];
        let mut out = Vec::new();
        downmix_to_mono_into(&data, 1, &mut out);
        assert_eq!(out, vec![0.1, -0.2, 0.3]);
    }

    /// Stereo input is averaged across BOTH channels — never "take channel
    /// 0" (design.md D2: some USB headsets put the mic on channel 1).
    #[test]
    fn downmix_to_mono_averages_stereo_channels() {
        // Frame 1: L=1.0, R=3.0 -> avg 2.0. Frame 2: L=-1.0, R=-1.0 -> avg -1.0.
        let data = [1.0, 3.0, -1.0, -1.0];
        let mut out = Vec::new();
        downmix_to_mono_into(&data, 2, &mut out);
        assert_eq!(out, vec![2.0, -1.0]);
    }

    /// Triangulation: a 4-channel device averages across all 4 channels,
    /// not just the first 2 — proves the downmix is not hardcoded to stereo.
    #[test]
    fn downmix_to_mono_averages_four_channels() {
        let data = [4.0, 0.0, 0.0, 0.0]; // one 4-channel frame, sum=4.0, avg=1.0
        let mut out = Vec::new();
        downmix_to_mono_into(&data, 4, &mut out);
        assert_eq!(out, vec![1.0]);
    }

    /// Empty input produces an empty output, regardless of channel count.
    #[test]
    fn downmix_to_mono_empty_input_is_empty_output() {
        let data: [f32; 0] = [];
        let mut out = Vec::new();
        downmix_to_mono_into(&data, 2, &mut out);
        assert_eq!(out, Vec::<f32>::new());
    }

    /// Reused-buffer scenario (the actual production usage pattern): a
    /// second, different call on the SAME `out` buffer must not leak or
    /// append stale samples from the previous call — `clear()` must
    /// genuinely reset content each time, not just be a no-op that happens
    /// to pass because `out` started empty.
    #[test]
    fn downmix_to_mono_into_reused_buffer_does_not_leak_previous_call() {
        let mut out = Vec::new();
        downmix_to_mono_into(&[1.0, 3.0], 2, &mut out); // -> [2.0]
        assert_eq!(out, vec![2.0]);
        downmix_to_mono_into(&[0.5, -0.2, 10.0, 20.0], 2, &mut out); // -> [0.15, 15.0]
        assert_eq!(
            out,
            vec![0.15, 15.0],
            "second call on a reused buffer must not retain the first call's samples"
        );
    }
}
