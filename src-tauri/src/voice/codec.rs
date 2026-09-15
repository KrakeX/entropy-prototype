//! Encoding y decoding de audio con el codec Opus.
//! Tasa de muestreo: 48kHz. Canales: 1 (mono). Frame: 20ms.
//!
//! `VoiceEncoder`/`VoiceDecoder` are the only types in this crate naming
//! `opus_rs` types directly (design.md D1). Errors from `opus_rs` are
//! `&'static str` and do not implement `std::error::Error`, so every call is
//! mapped through `.map_err(anyhow::Error::msg)` before crossing this
//! module's boundary — callers only ever see `anyhow::Error`.

use anyhow::Context;

/// Opus sampling rate, fixed and non-configurable (design.md D2).
#[allow(dead_code)]
pub const SAMPLE_RATE_HZ: i32 = 48_000;
/// Mono only — the voice pipeline does not carry stereo audio.
#[allow(dead_code)]
pub const CHANNELS: usize = 1;
/// 20 ms @ 48 kHz mono, fixed and non-configurable (design.md D2).
#[allow(dead_code)]
pub const FRAME_SAMPLES: usize = 960;
/// `MAX_VOICE_PAYLOAD_SIZE` — a wire-limit guard on the encode output buffer
/// only, NOT a rate-control mechanism. Actual rate control is
/// `OpusEncoder::bitrate_bps`, set explicitly at construction (design.md D2,
/// resolved via task 0.5 / engram #488).
#[allow(dead_code)]
pub const MAX_ENCODED_BYTES: usize = 1338;
/// Cap on consecutive PLC-concealed frames before falling back to silence
/// (design.md D3). Not consumed by this PR's scope (Phase 3, PR3).
#[allow(dead_code)]
pub const MAX_CONSECUTIVE_CONCEALED: u32 = 3;

/// Opus encoder adapter: fixed 48 kHz/mono/20 ms/64 kbps/Voip, wrapping
/// `opus_rs::OpusEncoder`. Reuses an internal `[u8; MAX_ENCODED_BYTES]`
/// scratch buffer so the 50 Hz hot path performs no per-frame allocation.
/// Not yet wired to the send task — that's #32's pipeline-integration scope
/// (explicitly out of this change, per tasks.md).
#[allow(dead_code)]
pub struct VoiceEncoder {
    encoder: opus_rs::OpusEncoder,
    scratch: [u8; MAX_ENCODED_BYTES],
}

#[allow(dead_code)]
impl VoiceEncoder {
    /// Constructs the encoder. `max_payload` is asserted against the wire
    /// budget derived from `entropy_protocol::voice::VoiceHeader::encoded_len()`
    /// (never a hand-duplicated literal) before any `opus_rs` allocation.
    pub fn new(max_payload: usize) -> anyhow::Result<Self> {
        let header = entropy_protocol::voice::VoiceHeader::default();
        let budget = entropy_protocol::constants::MAX_VOICE_PACKET_SIZE - header.encoded_len();
        anyhow::ensure!(
            max_payload <= budget,
            "requested max_payload ({max_payload}) exceeds the wire budget ({budget}) derived \
             from VoiceHeader::encoded_len()"
        );

        let mut encoder =
            opus_rs::OpusEncoder::new(SAMPLE_RATE_HZ, CHANNELS, opus_rs::Application::Voip)
                .map_err(anyhow::Error::msg)
                .context("failed to construct OpusEncoder")?;
        // Set explicitly rather than relying on the crate's current default
        // (also 64000 today) so the target survives a future crate upgrade
        // that changes it (design.md D2).
        encoder.bitrate_bps = 64_000;

        Ok(Self {
            encoder,
            scratch: [0u8; MAX_ENCODED_BYTES],
        })
    }

    /// Encodes one fixed-size 20 ms/48 kHz/mono PCM frame. Returns a bare
    /// Opus payload borrowed from the internal scratch buffer — no extra
    /// framing or crypto is added by this adapter.
    pub fn encode(&mut self, pcm: &[f32; FRAME_SAMPLES]) -> anyhow::Result<&[u8]> {
        let n = self
            .encoder
            .encode(pcm, FRAME_SAMPLES, &mut self.scratch)
            .map_err(anyhow::Error::msg)
            .context("opus encode failed")?;
        Ok(&self.scratch[..n])
    }
}

/// Opus decoder adapter wrapping `opus_rs::OpusDecoder`. Tracks the TOC byte
/// of the last successfully decoded frame so `conceal()` can synthesize a
/// 1-byte TOC-only packet for PLC (design.md D0/D3) — concealment is never
/// invoked via an empty slice and never via `decode_fec` (unreachable from
/// `opus_rs`'s public API; FEC stays fully out of scope). Not yet wired to
/// the receive task — that's #32's pipeline-integration scope (explicitly
/// out of this change, per tasks.md).
#[allow(dead_code)]
pub struct VoiceDecoder {
    decoder: opus_rs::OpusDecoder,
    last_toc: Option<u8>,
}

#[allow(dead_code)]
impl VoiceDecoder {
    pub fn new() -> anyhow::Result<Self> {
        let decoder = opus_rs::OpusDecoder::new(SAMPLE_RATE_HZ, CHANNELS)
            .map_err(anyhow::Error::msg)
            .context("failed to construct OpusDecoder")?;
        Ok(Self {
            decoder,
            last_toc: None,
        })
    }

    /// Decodes one Opus packet into a fixed-size 960-sample frame. Rejects
    /// (returns `Err`, never overruns `out`) any packet whose decoded sample
    /// count is not exactly `FRAME_SAMPLES` — an oversized frame is caught by
    /// `opus_rs` itself before touching the buffer (its internal
    /// `frame_size < decoded_total` check, since `frame_size` is always
    /// pinned to `FRAME_SAMPLES` here); an undersized frame decodes
    /// successfully at the `opus_rs` layer but is rejected here.
    pub fn decode(&mut self, pkt: &[u8], out: &mut [f32; FRAME_SAMPLES]) -> anyhow::Result<()> {
        let n = self
            .decoder
            .decode(pkt, FRAME_SAMPLES, &mut out[..])
            .map_err(anyhow::Error::msg)
            .context("opus decode failed")?;
        anyhow::ensure!(
            n == FRAME_SAMPLES,
            "decode produced {n} samples, expected exactly {FRAME_SAMPLES}"
        );
        if !pkt.is_empty() {
            self.last_toc = Some(pkt[0]);
        }
        Ok(())
    }

    /// Packet-loss concealment. NEVER FEC — no lost packet is recovered, only
    /// synthesized. Internally calls `decode()` with a synthesized 1-byte
    /// TOC-only packet (the last received frame's TOC byte), confirmed by D0
    /// (engram #483) to dispatch real SILK/CELT concealment via
    /// `FLAG_PACKET_LOST`. An empty-slice call is a different code path that
    /// unconditionally errors (`d0_plc_probe_frozen_regression`) and is never
    /// used here.
    pub fn conceal(&mut self, out: &mut [f32; FRAME_SAMPLES]) -> anyhow::Result<()> {
        let toc = self
            .last_toc
            .context("conceal() called with no prior decoded frame to derive a TOC byte from")?;
        let synthetic = [toc];
        let n = self
            .decoder
            .decode(&synthetic, FRAME_SAMPLES, &mut out[..])
            .map_err(anyhow::Error::msg)
            .context("opus PLC decode failed")?;
        anyhow::ensure!(
            n == FRAME_SAMPLES,
            "conceal() produced {n} samples, expected exactly {FRAME_SAMPLES}"
        );
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Phase 1/2 — Codec adapter core (tasks 1.1, 2.1-2.7, `client-codec-packaging`
// PR2). Constants + `VoiceEncoder`/`VoiceDecoder` wrapping `opus-rs`.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod adapter_core {
    use super::*;

    /// Task 1.1: `MAX_ENCODED_BYTES` must fit inside the wire packet budget
    /// after `VoiceHeader` framing overhead, derived from `entropy-protocol`
    /// at test time — never a hand-duplicated literal.
    #[test]
    fn max_encoded_bytes_fits_wire_budget() {
        let header = entropy_protocol::voice::VoiceHeader::default();
        let budget = entropy_protocol::constants::MAX_VOICE_PACKET_SIZE - header.encoded_len();
        assert!(
            MAX_ENCODED_BYTES <= budget,
            "MAX_ENCODED_BYTES ({MAX_ENCODED_BYTES}) exceeds the wire budget ({budget}) derived \
             from VoiceHeader::encoded_len() — a future header change shrank the budget below \
             the pinned payload size"
        );
    }

    /// A synthetic 20 ms/48 kHz/mono PCM tone (440 Hz, amplitude 0.5) —
    /// deterministic, non-silent, so a round-trip test proves the encoder and
    /// decoder actually ran real Opus logic rather than passing through an
    /// all-zero edge case.
    fn test_tone() -> [f32; FRAME_SAMPLES] {
        let mut pcm = [0.0f32; FRAME_SAMPLES];
        let freq_hz = 440.0f32;
        for (i, sample) in pcm.iter_mut().enumerate() {
            let t = i as f32 / SAMPLE_RATE_HZ as f32;
            *sample = 0.5 * (2.0 * std::f32::consts::PI * freq_hz * t).sin();
        }
        pcm
    }

    fn rms(a: &[f32], b: &[f32]) -> f32 {
        assert_eq!(a.len(), b.len());
        let sum_sq: f32 = a.iter().zip(b.iter()).map(|(x, y)| (x - y) * (x - y)).sum();
        (sum_sq / a.len() as f32).sqrt()
    }

    /// Task 2.1 [Req: Round-Trip Correctness — scenario 1]. RMS-tolerant, not
    /// bit-exact, because Opus is a lossy codec.
    #[test]
    fn encode_decode_round_trip() {
        let tone = test_tone();
        let mut encoder = VoiceEncoder::new(MAX_ENCODED_BYTES).expect("encoder construction");
        let mut decoder = VoiceDecoder::new().expect("decoder construction");

        let packet = encoder.encode(&tone).expect("encode must succeed");
        assert!(
            !packet.is_empty(),
            "encoding a non-silent tone must not produce an empty payload"
        );

        let mut decoded = [0.0f32; FRAME_SAMPLES];
        decoder
            .decode(packet, &mut decoded)
            .expect("decode must succeed");

        // Compare RMS *energy* (not sample-by-sample error): Opus's encoder
        // look-ahead/delay shifts the decoded waveform in time relative to
        // the input within a single cold frame, so a sample-aligned
        // difference is dominated by phase mismatch, not quality loss. An
        // energy-conservation check is delay-independent and still fails if
        // the decoder returns silence, near-zero noise, or a saturated/
        // garbage signal — a real behavioral proof that the frame round-
        // tripped through actual Opus encode/decode.
        let silence = [0.0f32; FRAME_SAMPLES];
        let tone_energy = rms(&tone, &silence);
        let decoded_energy = rms(&decoded, &silence);
        assert!(
            decoded_energy > 0.4 * tone_energy && decoded_energy < 1.6 * tone_energy,
            "decoded RMS energy {decoded_energy} is not within [0.4x, 1.6x] of the original \
             tone's RMS energy {tone_energy} — round trip lost or corrupted the signal"
        );
    }

    /// Triangulation for 2.1/2.2: a materially different frequency/amplitude
    /// than `test_tone()` must also round-trip with real energy — forces the
    /// encode/decode path to be genuine Opus logic, not a single-input fake.
    #[test]
    fn encode_decode_round_trip_different_tone() {
        let mut pcm = [0.0f32; FRAME_SAMPLES];
        let freq_hz = 880.0f32;
        for (i, sample) in pcm.iter_mut().enumerate() {
            let t = i as f32 / SAMPLE_RATE_HZ as f32;
            *sample = 0.2 * (2.0 * std::f32::consts::PI * freq_hz * t).sin();
        }

        let mut encoder = VoiceEncoder::new(MAX_ENCODED_BYTES).expect("encoder construction");
        let mut decoder = VoiceDecoder::new().expect("decoder construction");
        let packet = encoder.encode(&pcm).expect("encode must succeed");
        let mut decoded = [0.0f32; FRAME_SAMPLES];
        decoder
            .decode(packet, &mut decoded)
            .expect("decode must succeed");

        let silence = [0.0f32; FRAME_SAMPLES];
        let input_energy = rms(&pcm, &silence);
        let decoded_energy = rms(&decoded, &silence);
        assert!(
            decoded_energy > 0.4 * input_energy && decoded_energy < 1.6 * input_energy,
            "decoded RMS energy {decoded_energy} is not within [0.4x, 1.6x] of the input's RMS \
             energy {input_energy} for an 880 Hz/amplitude-0.2 tone"
        );
    }

    /// Task 2.3 [Req: Round-Trip Correctness — scenario 2]. Encoded output at
    /// 64 kbps must never exceed the `MAX_ENCODED_BYTES` wire budget.
    #[test]
    fn encoded_size_within_budget() {
        let tone = test_tone();
        let mut encoder = VoiceEncoder::new(MAX_ENCODED_BYTES).expect("encoder construction");
        let packet = encoder.encode(&tone).expect("encode must succeed");
        assert!(
            packet.len() <= MAX_ENCODED_BYTES,
            "encoded payload ({} bytes) exceeds MAX_ENCODED_BYTES ({MAX_ENCODED_BYTES})",
            packet.len()
        );
    }

    /// Triangulation for 2.3: a louder, higher-entropy signal (harder to
    /// compress) must also stay within budget — forces the bound to be a
    /// real property of the buffer/config, not an artifact of one quiet tone.
    #[test]
    fn encoded_size_within_budget_louder_signal() {
        let mut pcm = [0.0f32; FRAME_SAMPLES];
        for (i, sample) in pcm.iter_mut().enumerate() {
            // A near full-scale, higher-frequency tone plus a harmonic —
            // more spectral content than a single quiet sine, still valid
            // PCM in [-1.0, 1.0].
            let t = i as f32 / SAMPLE_RATE_HZ as f32;
            let base = (2.0 * std::f32::consts::PI * 3000.0 * t).sin();
            let harmonic = 0.3 * (2.0 * std::f32::consts::PI * 7000.0 * t).sin();
            *sample = (0.9 * (base + harmonic)).clamp(-1.0, 1.0);
        }
        let mut encoder = VoiceEncoder::new(MAX_ENCODED_BYTES).expect("encoder construction");
        let packet = encoder.encode(&pcm).expect("encode must succeed");
        assert!(
            packet.len() <= MAX_ENCODED_BYTES,
            "encoded payload ({} bytes) for a louder/higher-entropy signal exceeds \
             MAX_ENCODED_BYTES ({MAX_ENCODED_BYTES})",
            packet.len()
        );
    }

    /// Task 2.4 [Req: Bare Opus Payload]. `VoiceEncoder::encode` must add no
    /// extra framing/crypto: its output must be byte-identical to a raw
    /// `opus_rs::OpusEncoder` configured with the same fixed parameters,
    /// encoding the same input from equivalently fresh state.
    #[test]
    fn encode_output_matches_raw_opus_rs_bytes() {
        let tone = test_tone();

        let mut adapter_encoder =
            VoiceEncoder::new(MAX_ENCODED_BYTES).expect("adapter encoder construction");
        let adapter_packet = adapter_encoder.encode(&tone).expect("adapter encode");

        let mut raw_encoder =
            opus_rs::OpusEncoder::new(SAMPLE_RATE_HZ, CHANNELS, opus_rs::Application::Voip)
                .expect("raw opus_rs encoder construction");
        raw_encoder.bitrate_bps = 64_000;
        let mut raw_out = [0u8; MAX_ENCODED_BYTES];
        let raw_n = raw_encoder
            .encode(&tone, FRAME_SAMPLES, &mut raw_out)
            .expect("raw opus_rs encode");

        assert_eq!(
            adapter_packet,
            &raw_out[..raw_n],
            "adapter output diverges from opus_rs's raw encoder bytes — the adapter must add no \
             extra framing/crypto"
        );
    }

    /// Triangulation for 2.4: identity must hold for a second, different
    /// input too — not a coincidence of one specific tone.
    #[test]
    fn encode_output_matches_raw_opus_rs_bytes_different_input() {
        let mut pcm = [0.0f32; FRAME_SAMPLES];
        for (i, sample) in pcm.iter_mut().enumerate() {
            let t = i as f32 / SAMPLE_RATE_HZ as f32;
            *sample = 0.35 * (2.0 * std::f32::consts::PI * 220.0 * t).sin();
        }

        let mut adapter_encoder =
            VoiceEncoder::new(MAX_ENCODED_BYTES).expect("adapter encoder construction");
        let adapter_packet = adapter_encoder.encode(&pcm).expect("adapter encode");

        let mut raw_encoder =
            opus_rs::OpusEncoder::new(SAMPLE_RATE_HZ, CHANNELS, opus_rs::Application::Voip)
                .expect("raw opus_rs encoder construction");
        raw_encoder.bitrate_bps = 64_000;
        let mut raw_out = [0u8; MAX_ENCODED_BYTES];
        let raw_n = raw_encoder
            .encode(&pcm, FRAME_SAMPLES, &mut raw_out)
            .expect("raw opus_rs encode");

        assert_eq!(adapter_packet, &raw_out[..raw_n]);
    }

    /// Task 2.5 [Req: PLC-Only Concealment — scenario "No recovery API
    /// exists"]. Scans this module's own source for `pub fn` declarations:
    /// asserts none names a retransmission/NACK/FEC-decode function, and
    /// (so the check is not a vacuous absence-only assertion — see the
    /// strict-TDD assertion quality rules) that the expected real adapter
    /// functions ARE present. Would fail if a recovery API were ever added.
    #[test]
    fn no_recovery_api_surface() {
        let source = include_str!("codec.rs");
        let mut pub_fn_names = Vec::new();
        for line in source.lines() {
            if let Some(rest) = line.trim_start().strip_prefix("pub fn ") {
                let name = rest
                    .split(|c: char| c == '(' || c.is_whitespace())
                    .next()
                    .unwrap_or("");
                pub_fn_names.push(name.to_string());
            }
        }

        assert!(
            pub_fn_names.iter().any(|n| n == "encode"),
            "expected the adapter's public surface to still expose encode()"
        );
        assert!(
            pub_fn_names.iter().any(|n| n == "decode"),
            "expected the adapter's public surface to still expose decode()"
        );

        let forbidden_substrings = ["decode_fec", "nack", "retransmit", "request_resend"];
        for name in &pub_fn_names {
            let lower = name.to_lowercase();
            for forbidden in forbidden_substrings {
                assert!(
                    !lower.contains(forbidden),
                    "codec.rs exposes a recovery-implying public function `{name}` (contains \
                     {forbidden:?}) — PLC-only concealment forbids retransmission/NACK/FEC-decode \
                     APIs"
                );
            }
        }
    }

    /// Task 2.6 [Req: PLC-Only Concealment — scenario "Missing frame triggers
    /// PLC"]. A decoder primed with a prior real, successfully decoded frame
    /// must produce a full-length frame from `conceal()` without error —
    /// dispatching real SILK/CELT concealment via a synthesized TOC-only
    /// packet, never an empty slice (D0/`d0_plc_probe_frozen_regression`).
    #[test]
    fn conceal_after_prior_frame_produces_full_frame() {
        let tone = test_tone();
        let mut encoder = VoiceEncoder::new(MAX_ENCODED_BYTES).expect("encoder construction");
        let mut decoder = VoiceDecoder::new().expect("decoder construction");

        let packet = encoder.encode(&tone).expect("encode must succeed");
        let mut primed = [0.0f32; FRAME_SAMPLES];
        decoder
            .decode(packet, &mut primed)
            .expect("priming decode must succeed");

        let mut concealed = [0.0f32; FRAME_SAMPLES];
        decoder
            .conceal(&mut concealed)
            .expect("conceal must succeed after a prior decoded frame");

        let silence = [0.0f32; FRAME_SAMPLES];
        let concealed_energy = rms(&concealed, &silence);
        assert!(
            concealed_energy > 0.0,
            "conceal() after a real voiced frame produced all-silence output — expected real \
             PLC content, not a silent fallback"
        );
    }

    /// Triangulation for 2.6: `conceal()` with NO prior decoded frame has no
    /// TOC to synthesize from and must fail loudly rather than guess.
    #[test]
    fn conceal_without_prior_frame_errors() {
        let mut decoder = VoiceDecoder::new().expect("decoder construction");
        let mut out = [0.0f32; FRAME_SAMPLES];
        let result = decoder.conceal(&mut out);
        assert!(
            result.is_err(),
            "conceal() with no prior successfully decoded frame must return Err, not guess a TOC"
        );
    }

    /// Task 2.7 [Req: Round-Trip Correctness]. A packet encoding a LARGER
    /// frame (40 ms / 1920 samples) than `FRAME_SAMPLES` must be rejected
    /// with `Err`, never overrun the fixed 960-sample output buffer.
    /// `opus_rs` itself catches this (its `frame_size < decoded_total`
    /// check, since this adapter always passes `frame_size = FRAME_SAMPLES`)
    /// before ever touching the buffer.
    #[test]
    fn decode_rejects_oversized_frame() {
        // Hand-built TOC byte (RFC 6716 §3.1 Table 2), not produced by our
        // own `VoiceEncoder`: at 48 kHz/Voip, opus_rs's automatic SILK/CELT/
        // Hybrid mode selection never lands on a duration above 20 ms
        // (fullband forces Hybrid, and Hybrid supports only 10/20 ms), so a
        // >20 ms packet cannot be produced by encoding through this adapter
        // at all — this test proves the decoder-side guard independently of
        // that encoder behavior. Config 2 = SILK-only, narrowband, 40 ms;
        // stereo bit = 0; code = 0 (one frame). `frame_samples_from_toc`
        // derives 48_000 * 40 / 1000 = 1920 samples purely from this byte,
        // before any payload bits are parsed.
        // bits 7-3 = config 2 (SILK-only, NB, 40 ms), bit 2 = stereo (0), bits 1-0 = code (0)
        let toc_silk_nb_40ms: u8 = 0b0001_0000;
        let oversized_packet = [toc_silk_nb_40ms, 0x00];

        let mut decoder = VoiceDecoder::new().expect("decoder construction");
        let mut out = [0.0f32; FRAME_SAMPLES];
        let result = decoder.decode(&oversized_packet, &mut out);
        assert!(
            result.is_err(),
            "decode() must reject a TOC-declared 40 ms/1920-sample packet against a fixed \
             960-sample buffer, not overrun it — got {result:?}"
        );
    }

    /// Triangulation for 2.7: a packet encoding a SMALLER frame (10 ms / 480
    /// samples) decodes successfully at the `opus_rs` layer (it zero-fills
    /// the remainder) but must still be rejected here because the sample
    /// count is not exactly `FRAME_SAMPLES` — this is the specific case the
    /// adapter's own `n == FRAME_SAMPLES` check exists for.
    #[test]
    fn decode_rejects_undersized_frame() {
        let undersized_samples = FRAME_SAMPLES / 2; // 480 = 10 ms @ 48 kHz
        let pcm = vec![0.0f32; undersized_samples];
        let mut raw_encoder =
            opus_rs::OpusEncoder::new(SAMPLE_RATE_HZ, CHANNELS, opus_rs::Application::Voip)
                .expect("raw opus_rs encoder construction");
        let mut raw_out = [0u8; MAX_ENCODED_BYTES];
        let n = raw_encoder
            .encode(&pcm, undersized_samples, &mut raw_out)
            .expect("encoding a 10 ms frame must succeed");

        let mut decoder = VoiceDecoder::new().expect("decoder construction");
        let mut out = [0.0f32; FRAME_SAMPLES];
        let result = decoder.decode(&raw_out[..n], &mut out);
        assert!(
            result.is_err(),
            "decode() must reject a 10 ms/480-sample packet — the adapter always expects \
             exactly FRAME_SAMPLES (960) samples per packet"
        );
    }
}

// ---------------------------------------------------------------------------
// Phase 0 — D0 blocking gate (tasks 0.1-0.5, `client-codec-packaging`)
//
// Question (design.md D0): is packet-loss concealment invocable at all
// through `OpusDecoder::decode`? The experiment is a literal, single call:
// `decode(&[], 960, &mut out)` against the pinned `opus-rs = "=0.1.33"`
// crate (Rust path `opus_rs`, crates.io name `opus-rs`; see Cargo.toml).
// ---------------------------------------------------------------------------
#[cfg(test)]
mod d0_plc_probe {
    use std::panic::{self, AssertUnwindSafe};

    /// D0 exploratory probe (task 0.2): classify `decode(&[], 960, &mut out)`
    /// into exactly one of Outcome A (Ok, concealment), Outcome B (Err), or
    /// Outcome C (panic — caught via `catch_unwind` so the run is classified,
    /// not just aborted). Run with: `cargo test d0_plc_probe -- --nocapture`.
    #[test]
    fn d0_plc_probe() {
        let mut decoder =
            opus_rs::OpusDecoder::new(48_000, 1).expect("decoder construction must succeed");
        let mut out = [0.0f32; 960];

        let result = panic::catch_unwind(AssertUnwindSafe(|| decoder.decode(&[], 960, &mut out)));

        match result {
            Ok(Ok(n)) => {
                println!(
                    "D0 OUTCOME A: decode(&[], 960, &mut out) returned Ok({n}) samples \
                     (concealment invocable via an empty slice)"
                );
            }
            Ok(Err(e)) => {
                println!(
                    "D0 OUTCOME B: decode(&[], 960, &mut out) returned Err({e:?}) \
                     (no concealment via an empty slice)"
                );
            }
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "<non-string panic payload>".to_string());
                println!("D0 OUTCOME C: decode(&[], 960, &mut out) panicked: {msg}");
            }
        }
    }

    /// D0 frozen regression (task 0.4): permanently asserts the OBSERVED
    /// behavior of `d0_plc_probe` so a future `opus-rs` upgrade cannot
    /// silently change the packet-loss position without failing this test.
    ///
    /// Observed on `opus-rs` 0.1.33 (source: `~/.cargo/registry/src/.../
    /// opus-rs-0.1.33/src/lib.rs`, `OpusDecoder::decode`, lines 1167-1169):
    /// `decode` hard-rejects a fully empty `input` slice *before* any TOC
    /// parsing or concealment dispatch —
    /// `if input.is_empty() { return Err("Input packet empty"); }`.
    ///
    /// => OUTCOME B: concealment is NOT invocable through a truly empty
    /// slice. See `d0_supplementary_toc_only_probe` below for a materially
    /// different call shape that the same source review found wired to a
    /// real internal PLC path.
    #[test]
    fn d0_plc_probe_frozen_regression() {
        let mut decoder =
            opus_rs::OpusDecoder::new(48_000, 1).expect("decoder construction must succeed");
        let mut out = [0.0f32; 960];

        let result = decoder.decode(&[], 960, &mut out);

        assert_eq!(
            result,
            Err("Input packet empty"),
            "D0 outcome changed: opus-rs's decode(&[], ..) no longer returns \
             Err(\"Input packet empty\"). Re-run the D0 investigation and \
             update the escalation record before resuming codec work — this \
             assertion freezes OUTCOME B."
        );
    }

    /// Supplementary investigation (pairs with 0.3's "search the source, not
    /// the docs" mandate): the SAME source review that confirmed
    /// `decode(&[], ..)` errors also found `OpusDecoder::decode` treats a
    /// **1-byte, TOC-only** input (`input.len() <= 1`, AFTER the empty-slice
    /// guard) as a lost/DTX frame and dispatches it through a real internal
    /// PLC path (`lib.rs` lines 1177-1180 and 1454/1626: `lost_frame` /
    /// `lost_flag` feed `FLAG_PACKET_LOST` into the SILK/CELT decode calls).
    ///
    /// This is NOT the call the D0 experiment specifies and is NOT a
    /// frozen/required assertion — the codec adapter's shape is a Phase 2+
    /// decision blocked on the user's D0/D0.5 escalation answer. It is
    /// recorded here only as evidence for that escalation: whether
    /// concealment is invocable AT ALL depends on which call shape is used,
    /// and `decode(&[], ..)` (the literal D0 experiment) is not that shape.
    #[test]
    fn d0_supplementary_toc_only_probe() {
        let mut encoder = opus_rs::OpusEncoder::new(48_000, 1, opus_rs::Application::Voip)
            .expect("encoder construction must succeed");
        let pcm = [0.0f32; 960];
        let mut enc_out = [0u8; 160];
        let n = encoder
            .encode(&pcm, 960, &mut enc_out)
            .expect("encoding a silent frame must succeed");

        let mut decoder =
            opus_rs::OpusDecoder::new(48_000, 1).expect("decoder construction must succeed");

        // Prime the decoder with one real, successfully decoded frame first
        // (matches the spec's "decoder with prior successfully decoded
        // frames" precondition for PLC).
        let mut warm_out = [0.0f32; 960];
        decoder
            .decode(&enc_out[..n], 960, &mut warm_out)
            .expect("priming decode of a real frame must succeed");

        let toc = enc_out[0];
        let mut plc_out = [0.0f32; 960];
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            decoder.decode(&[toc], 960, &mut plc_out)
        }));

        match result {
            Ok(Ok(n)) => println!(
                "D0 SUPPLEMENTARY: decode(&[toc], 960, &mut out) (1-byte TOC-only \
                 packet) returned Ok({n}) samples — a real internal PLC path IS \
                 reachable, just not via a fully empty slice"
            ),
            Ok(Err(e)) => {
                println!("D0 SUPPLEMENTARY: decode(&[toc], 960, &mut out) returned Err({e:?})")
            }
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "<non-string panic payload>".to_string());
                println!("D0 SUPPLEMENTARY: decode(&[toc], 960, &mut out) panicked: {msg}");
            }
        }
    }
}
