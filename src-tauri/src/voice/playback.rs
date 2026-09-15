//! Reproducción de audio recibido usando cpal.
//!
//! Design.md D1: MUST use `Host::default_output_device()` only — same
//! ALSA/PipeWire-plugin-interception rationale as `capture.rs`.
//! Design.md D5: `cpal::Stream` is not `Send` at cpal 0.15.3 — the device
//! and stream live entirely on their own `std::thread`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::HeapCons;
use ringbuf::traits::Consumer;

/// Target sample rate, fixed per design.md D3 (matches `codec.rs`'s Opus
/// rate — `SAMPLE_RATE_HZ`).
const TARGET_SAMPLE_RATE: cpal::SampleRate = cpal::SampleRate(48_000);

/// How often the playback thread checks the stop flag while parked. Bounds
/// teardown latency without a busy-spin or requiring an explicit
/// `Thread::unpark()` call from `stop()`.
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Pure D3 negotiation, identical shape to `capture::negotiate_input_config`
/// (design.md D3: "identical shape both directions"). No I/O — testable
/// without real hardware. Uses `try_with_sample_rate` (never the panicking
/// `with_sample_rate`).
fn negotiate_output_config(
    configs: impl Iterator<Item = cpal::SupportedStreamConfigRange>,
) -> Option<cpal::SupportedStreamConfig> {
    configs
        .filter(|range| range.sample_format() == cpal::SampleFormat::F32)
        .filter_map(|range| range.try_with_sample_rate(TARGET_SAMPLE_RATE))
        .min_by_key(|config| config.channels())
}

/// Pure fill logic (design.md D2): pops up to `out.len() / channels` mono
/// samples from `consumer` via the wait-free, non-blocking `pop_slice`,
/// fills any shortfall with `0.0` (underrun ⇒ silence, NEVER a stale
/// repeat), and duplicates each mono sample across every output channel.
/// `scratch` is caller-owned and reused across calls: `clear()` +
/// `resize(.., 0.0)` re-zero it in place without dropping its allocated
/// capacity, so once warmed up to the stream's steady-state buffer size
/// this performs NO heap allocation — required for an RT-safe callback,
/// same as `capture::downmix_to_mono_into`.
fn fill_output_from_ring_into(
    consumer: &mut HeapCons<f32>,
    channels: usize,
    out: &mut [f32],
    scratch: &mut Vec<f32>,
) {
    if channels == 0 {
        return;
    }
    let mono_needed = out.len() / channels;
    scratch.clear();
    scratch.resize(mono_needed, 0.0);
    consumer.pop_slice(scratch); // fills [0..popped); [popped..mono_needed) stays the 0.0 from resize

    for (frame_idx, &sample) in scratch.iter().enumerate() {
        let base = frame_idx * channels;
        for ch in 0..channels {
            out[base + ch] = sample;
        }
    }
}

/// Spawns the cpal output stream on its own thread (design.md D1/D5) and
/// wires its callback to `fill_output_from_ring_into` (design.md D2).
/// Blocks the CALLING thread (via a readiness channel) until the stream has
/// either started successfully or failed to start, so
/// `VoiceSession::start()` can propagate a real startup error instead of
/// racing an unobservable background failure.
#[allow(dead_code)]
pub fn spawn_playback_thread(
    mut consumer: HeapCons<f32>,
    stop: Arc<AtomicBool>,
) -> anyhow::Result<std::thread::JoinHandle<()>> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<anyhow::Result<()>>();

    let handle = std::thread::spawn(move || {
        let build_result = (|| -> anyhow::Result<cpal::Stream> {
            let host = cpal::default_host();
            let device = host.default_output_device().context(
                "no default output device (design.md D1: default_output_device() only)",
            )?;
            let supported = negotiate_output_config(
                device
                    .supported_output_configs()
                    .context("failed to query supported output configs")?,
            )
            .context("output device has no f32 config supporting 48 kHz")?;
            let channels = supported.channels() as usize;
            let config = supported.config();
            // Pre-reserved once, outside the callback, and reused every
            // call (see fill_output_from_ring_into's doc comment).
            let mut mono_scratch: Vec<f32> = Vec::with_capacity(4096);

            let stream = device.build_output_stream(
                &config,
                move |data: &mut [f32], _info: &cpal::OutputCallbackInfo| {
                    fill_output_from_ring_into(&mut consumer, channels, data, &mut mono_scratch);
                },
                |err| tracing::warn!(error = %err, "voice playback stream error"),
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
            "playback thread startup timed out waiting for readiness signal"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ringbuf::HeapRb;
    use ringbuf::traits::Split;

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

    /// Task 2.4 [Req: Receive-Decode-Mix-Playback Pipeline — config
    /// negotiation, design.md D3]. Identical shape to
    /// `capture::negotiate_input_config` (design.md D3: "identical shape
    /// both directions"). No configs ⇒ `None`, never a panic.
    #[test]
    fn negotiate_output_config_none_when_no_configs() {
        assert_eq!(negotiate_output_config(std::iter::empty()), None);
    }

    /// An f32 config whose range does not cover 48 kHz ⇒ `None` — proves
    /// `try_with_sample_rate` (never the panicking `with_sample_rate`) is
    /// used.
    #[test]
    fn negotiate_output_config_none_when_rate_out_of_range() {
        let configs = vec![f32_range(2, 8_000, 44_100, cpal::SampleFormat::F32)];
        assert_eq!(negotiate_output_config(configs.into_iter()), None);
    }

    /// Triangulation: among several f32 configs covering 48 kHz, the one
    /// with the FEWEST channels wins.
    #[test]
    fn negotiate_output_config_prefers_fewest_channels() {
        let configs = vec![
            f32_range(2, 44_100, 48_000, cpal::SampleFormat::F32),
            f32_range(1, 44_100, 48_000, cpal::SampleFormat::F32),
        ];
        let result = negotiate_output_config(configs.into_iter())
            .expect("at least one covering f32 config must be selected");
        assert_eq!(result.channels(), 1);
        assert_eq!(result.sample_rate(), cpal::SampleRate(48_000));
    }

    /// Task 2.4 [Req: Receive-Decode-Mix-Playback Pipeline — underrun fill,
    /// design.md D2]. An empty ring (underrun) fills the ENTIRE output with
    /// `0.0` — never a stale repeat.
    #[test]
    fn fill_output_underrun_fills_silence() {
        let rb = HeapRb::<f32>::new(16);
        let (_prod, mut cons) = rb.split();
        let mut out = [9.0f32; 4]; // pre-filled with a sentinel to prove it gets overwritten
        let mut scratch = Vec::new();

        fill_output_from_ring_into(&mut cons, 2, &mut out, &mut scratch);

        assert_eq!(out, [0.0, 0.0, 0.0, 0.0]);
    }

    /// A fully available ring (mono, single channel) passes samples through
    /// unaltered.
    #[test]
    fn fill_output_mono_passthrough_when_ring_has_data() {
        use ringbuf::traits::Producer;

        let rb = HeapRb::<f32>::new(16);
        let (mut prod, mut cons) = rb.split();
        prod.push_slice(&[0.1, 0.2]);

        let mut out = [0.0f32; 2];
        let mut scratch = Vec::new();
        fill_output_from_ring_into(&mut cons, 1, &mut out, &mut scratch);

        assert_eq!(out, [0.1, 0.2]);
    }

    /// Each mono sample is DUPLICATED across every output channel (design.md
    /// D2), not written once and left zero elsewhere.
    #[test]
    fn fill_output_duplicates_mono_sample_across_channels() {
        use ringbuf::traits::Producer;

        let rb = HeapRb::<f32>::new(16);
        let (mut prod, mut cons) = rb.split();
        prod.push_slice(&[0.5]);

        let mut out = [0.0f32; 2]; // 1 frame * 2 channels
        let mut scratch = Vec::new();
        fill_output_from_ring_into(&mut cons, 2, &mut out, &mut scratch);

        assert_eq!(out, [0.5, 0.5]);
    }

    /// Triangulation: a PARTIAL underrun (ring has fewer samples than
    /// needed) fills only the missing tail with `0.0`, leaving the
    /// available samples intact — never repeats the last real sample into
    /// the gap.
    #[test]
    fn fill_output_partial_underrun_fills_only_missing_tail() {
        use ringbuf::traits::Producer;

        let rb = HeapRb::<f32>::new(16);
        let (mut prod, mut cons) = rb.split();
        prod.push_slice(&[0.3]); // only 1 of the 2 mono samples needed

        let mut out = [9.0f32; 4]; // need 2 mono samples * 2 channels
        let mut scratch = Vec::new();
        fill_output_from_ring_into(&mut cons, 2, &mut out, &mut scratch);

        assert_eq!(out, [0.3, 0.3, 0.0, 0.0]);
    }

    /// Reused-scratch scenario (the actual production usage pattern): an
    /// underrun call that zero-fills `scratch`, followed by a call that DOES
    /// have data, must not leak the first call's stale zeros or any other
    /// prior content — proves `scratch` is genuinely reset each call, not
    /// just lucky because it started empty.
    #[test]
    fn fill_output_reused_scratch_does_not_leak_previous_call() {
        use ringbuf::traits::Producer;

        let rb = HeapRb::<f32>::new(16);
        let (mut prod, mut cons) = rb.split();
        let mut scratch = Vec::new();

        // First call: underrun, everything zero.
        let mut out1 = [1.0f32; 2];
        fill_output_from_ring_into(&mut cons, 1, &mut out1, &mut scratch);
        assert_eq!(out1, [0.0, 0.0]);

        // Second call, same reused `scratch`: ring now has real data.
        prod.push_slice(&[0.7, -0.4]);
        let mut out2 = [1.0f32; 2];
        fill_output_from_ring_into(&mut cons, 1, &mut out2, &mut scratch);
        assert_eq!(
            out2,
            [0.7, -0.4],
            "second call on a reused scratch buffer must reflect the new ring contents, not leak stale zeros"
        );
    }
}
