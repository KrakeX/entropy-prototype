# Tasks: Client Opus Codec Dependency + macOS Microphone Entitlements

Scope: codec dependency + macOS mic entitlements ONLY (per proposal #470). CI, signing,
notarization, and the voice pipeline itself (#32) are OUT of scope. This change touches only:
`src-tauri/Cargo.toml`, `src-tauri/src/voice/codec.rs`, `src-tauri/Entitlements.plist` (new),
`src-tauri/Info.plist` (new), `src-tauri/tauri.conf.json` — per design #473's File Changes table.
No `udp_client.rs`/`mixer.rs`/`capture.rs` wiring: that pipeline integration is #32's job.

## Review Workload Forecast

| Field                   | Value                                                                                                                                                   |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Estimated changed lines | ~320–420 (`codec.rs` adapter+tests ~250–320; `Entitlements.plist`+`Info.plist` ~35; `Cargo.toml`+`tauri.conf.json` ~6; D0 experiment/regression ~15–25) |
| 400-line budget risk    | Medium (borderline; single `conceal()` implementation confirmed sufficient post-0.5 resolution — no dual real/silence-fallback branch needed)           |
| Chained PRs recommended | Yes                                                                                                                                                     |
| Suggested split         | PR 1 (D0 gate) → PR 2 (codec core) → PR 3 (loss/panic), parallel PR 4 (entitlements)                                                                    |
| Delivery strategy       | ask-on-risk (default; not overridden by orchestrator context)                                                                                           |
| Chain strategy          | pending — user must choose stacked-to-main vs feature-branch-chain                                                                                      |

Decision needed before apply: Yes
Chained PRs recommended: Yes
Chain strategy: pending
400-line budget risk: Medium

### Suggested Work Units

| Unit | Goal                                                              | Likely PR              | Focused test command                           | Runtime harness                                                                                             | Rollback boundary                                                     |
| ---- | ----------------------------------------------------------------- | ---------------------- | ---------------------------------------------- | ----------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| 1    | D0 gate + `opus-rs` dependency                                    | PR 1                   | `cargo test -p entropy-client d0_`             | N/A — pure Rust test, no audio hardware                                                                     | Revert `Cargo.toml` dep line + remove D0 test                         |
| 2    | Codec adapter core (round-trip/size/bare-payload/no-recovery-API) | PR 2                   | `cargo test -p entropy-client voice::codec::`  | N/A — pure unit tests                                                                                       | Revert adapter methods in `codec.rs`; restore `todo!()` stubs         |
| 3    | Loss policy, instrumentation, panic safety                        | PR 3                   | `cargo test -p entropy-client voice::codec::`  | Manual mic loopback smoke (#32's approved Strict-TDD exception), or N/A if kept pure-logic-only             | Revert added functions/tests in `codec.rs`, independent of Unit 2     |
| 4    | macOS entitlements + bundle verification                          | PR 4 (parallel to 1–3) | N/A — static plist/JSON check, no `cargo test` | `tauri build --bundles app --target aarch64-apple-darwin` then `codesign -d --entitlements -` + `plutil -p` | Delete `Entitlements.plist`/`Info.plist`; revert `bundle.macOS` block |

## Phase 0: D0 Blocking Gate (sequential, must run first)

- [x] 0.1 Add `opus-rs = "=0.1.33"` to `src-tauri/Cargo.toml` (replaces commented line 28). [Req: Pure-Rust Opus Dependency — both scenarios] (static check: `cargo build`, no C toolchain)
  - Resolved crates.io name is `opus-rs` (hyphen), not `opus_rs` (docs.rs/Rust `use` path uses the underscore form). Verified via `cargo info opus-rs`/`cargo add opus-rs@=0.1.33`. Pinned exactly `opus-rs = "=0.1.33"`. `cargo build --lib -p entropy-client` succeeds; no `cc`/build.rs pulled in by the crate — no C toolchain required.
- [x] 0.2 Write the D0 exploratory probe as a `#[test]` in `src-tauri/src/voice/codec.rs`: `OpusDecoder::new(48_000,1)` then `decode(&[], 960, &mut out)`; run `cargo test d0_plc_probe -- --nocapture`, record literal result (Ok+samples / Err / panic). (automated, exploratory)
  - Result: **OUTCOME B** — `Err("Input packet empty")`, via `catch_unwind`-wrapped call (no panic).
- [x] 0.3 Paired investigation: inspect `opus-rs` source/`cargo doc --no-deps --document-private-items` for a bitrate CTL/setter in the undocumented 98.32%. Record found/not-found. (manual/static source inspection)
  - **FOUND.** `OpusEncoder` has a public, wired field `pub bitrate_bps: i32` (`lib.rs:104`, default `64000` at `lib.rs:398`, clamped `[500, 3_000_000]` and consumed internally at `lib.rs:489/507/574/...`). This is a real bitrate setter absent from docs.rs's 1.68%-documented surface. Also found (not required by 0.3 but directly relevant to the escalation bundle): `pub use_inband_fec: bool` and `pub packet_loss_perc: i32` (`lib.rs:108,110`), wired into SILK's `lbrr_enabled`/`use_in_band_fec` (`lib.rs:640-643`) — a public encoder-side FEC toggle, contradicting research C6's "no FEC API" as currently written.
- [x] 0.4 DECISION POINT: classify D0 outcome (A/B/C) and 0.3's finding; freeze 0.2 into a permanent regression assertion matching observed behavior. (automated regression test)
  - **Outcome A** (concealment invocable) → continue to Phase 1–4 tasks tagged `[A]`.
  - **Outcome B or C** (not invocable) → 0.5 is mandatory before any Phase 2+ work beyond stubs.
  - Classified **B**. Frozen as `d0_plc_probe_frozen_regression` (`cargo test d0_ -- --nocapture`: 3 passed, 0 failed).
- [x] 0.5 `[B/C only]` ESCALATE to the user, together, in one decision request: (1) no FEC API (research C6), (2) no invocable PLC entry point (this outcome), (3) no visible bitrate control (0.3). Include the `unsafe-libopus` alternative and its ~22-month staleness. STOP further codec work until answered. (manual — human decision gate, not a test)
  - **RESOLVED 2026-09-15 (engram #488).** User decision: keep proposal #470's binding position — PLC-only concealment, accept and document degradation, no FEC — reconfirmed (not reversed) after re-evaluating against the D0 result. All three original premises were revised before the decision: bitrate control exists (`bitrate_bps`, 0.3), PLC is invocable via a TOC-only `decode` call (`d0_supplementary_toc_only_probe` — a different shape than the literal empty-slice D0 experiment), and FEC exists encoder-side but stays unusable end-to-end because the decoder can't consume it (`decode_fec` unreachable from the public API) — so FEC remains out of scope regardless. `proposal.md` and `design.md` were corrected accordingly (D0/D2/D3 rewritten; `MAX_ENCODED_BYTES` 160→1338). Phase 1–4 codec work is UNBLOCKED. The 2.6a `[A only]` / 2.6b `[B/C only]` split below no longer applies — see 2.6.

Phase 1.2–1.4 and Phase 5 (macOS entitlements) are independent of D0 and may run in parallel.

## Phase 1: Foundation

- [x] 1.1 In `src-tauri/src/voice/codec.rs`, add constants `SAMPLE_RATE_HZ=48_000`, `CHANNELS=1`, `FRAME_SAMPLES=960`, `MAX_ENCODED_BYTES=1338` (`MAX_VOICE_PAYLOAD_SIZE` — a wire-limit guard only; actual rate control is `OpusEncoder::bitrate_bps`, set explicitly per D2/0.5), `MAX_CONSECUTIVE_CONCEALED=3`, plus a startup assert `MAX_ENCODED_BYTES <= MAX_VOICE_PACKET_SIZE - VoiceHeader::encoded_len()`, derived not literal, reading `entropy-protocol` (read-only). [Req: Fixed Encoding Parameters] (automated assert + static check)
  - Added all 5 constants. The "startup assert" lives in two places: a standalone unit test (`max_encoded_bytes_fits_wire_budget`) proving the constant relationship at test time, and a runtime `anyhow::ensure!` inside `VoiceEncoder::new(max_payload)` comparing against `MAX_VOICE_PACKET_SIZE - VoiceHeader::default().encoded_len()` — both derived from `entropy_protocol`, never a literal duplicate.
- [ ] 1.2 Create `src-tauri/Entitlements.plist` with `com.apple.security.device.audio-input=true`, `com.apple.security.cs.allow-jit=true`, `com.apple.security.cs.allow-unsigned-executable-memory=true`. [Req: Entitlements File Present — both scenarios] (static plist parse)
- [ ] 1.3 Create `src-tauri/Info.plist` with a non-empty `NSMicrophoneUsageDescription`. [Req: Microphone Usage Description Configured — scenario 1] (static check)
- [ ] 1.4 Modify `src-tauri/tauri.conf.json`: add `bundle.macOS.entitlements="Entitlements.plist"` and `bundle.macOS.minimumSystemVersion="10.15"`. [Req: Bundle Config References Entitlements — both scenarios] (static JSON check)

## Phase 2: Codec Adapter Core (TDD)

- [x] 2.1 RED: failing test `encode_decode_round_trip` in `codec.rs` — synthetic 20 ms/48 kHz/mono PCM, RMS-tolerant (not bit-exact). [Req: Round-Trip Correctness — scenario 1]
  - RED confirmed by compile failure (`E0433: cannot find type VoiceEncoder/VoiceDecoder`) before implementation existed. Final assertion compares RMS _energy_ (not sample-aligned error) because Opus's encoder look-ahead/delay shifts the decoded waveform in time within a single cold frame — a sample-by-sample diff is dominated by phase mismatch, not quality loss; energy conservation is delay-independent and still fails on silence/garbage/saturation. Triangulated with a second tone (different frequency/amplitude).
- [x] 2.2 GREEN: implement `VoiceEncoder::new/encode` and `VoiceDecoder::new/decode` wrapping `OpusEncoder`/`OpusDecoder` (D1), `.map_err(anyhow::Error::msg).context(..)`; replace `todo!()` stubs. [Req: Fixed Encoding Parameters]
  - Implemented both structs; `bitrate_bps = 64_000` set explicitly at construction (not relying on the crate default). `todo!()` stubs (`encode_frame`/`decode_frame`) removed — grepped the whole crate first to confirm no external callers (voice pipeline wiring is #32's job, out of scope here).
- [x] 2.3 RED→GREEN: test + impl asserting encoded length ≤ `MAX_ENCODED_BYTES` (≤ 1338 payload budget), using a reused `[u8; MAX_ENCODED_BYTES]` scratch buffer (no per-frame alloc). [Req: Round-Trip Correctness — scenario 2]
  - Bound is structurally guaranteed by the fixed-size scratch buffer (passes immediately once written, no RED possible — same category as 2.5/2.7's oversized case). Triangulated with a louder, higher-entropy two-tone signal to prove the bound holds under harder-to-compress content, not just a quiet sine.
- [x] 2.4 RED→GREEN: test + confirm encoder output equals `opus-rs`'s raw bytes — no extra framing/crypto added by the adapter. [Req: Bare Opus Payload]
  - Compares `VoiceEncoder::encode` output against a freshly constructed raw `opus_rs::OpusEncoder` (same fixed params, same `bitrate_bps`) encoding the same input — byte-identical. Triangulated with a second, different tone.
- [x] 2.5 RED→GREEN: interface-inspection test asserting `codec.rs`'s public surface has no retransmission/NACK/FEC-decode function. [Req: PLC-Only Concealment — scenario "No recovery API exists"]
  - Implemented as a source-scan test (`include_str!(file!())`-equivalent) over `pub fn` declaration lines only (not full-text search, so explanatory doc comments mentioning `decode_fec` don't false-positive). Positively asserts `encode`/`decode` ARE present so the check isn't a vacuous absence-only assertion. Run and confirmed passing BEFORE `conceal()` existed (task order: 2.5 precedes 2.6).
- [x] 2.6 GREEN: implement `VoiceDecoder::conceal()` by calling `decode()` with a synthesized 1-byte TOC-only packet (the last received frame's TOC byte) — confirmed by D0 (engram #483, resolved via 0.5) to dispatch real SILK/CELT concealment via `FLAG_PACKET_LOST`; never an empty slice, never `decode_fec`. [Req: PLC-Only Concealment — scenario "Missing frame triggers PLC"]
  - RED confirmed by compile failure (`E0599: no method named conceal`) before implementation. Triangulated: conceal() after a real prior frame produces non-silent output (real PLC content); conceal() with NO prior frame returns `Err` (no TOC to synthesize from, never guesses).
- [x] 2.7 RED→GREEN: test + impl — `decode` rejects results ≠ 960 samples and returns `Err` (not an overrun) for an oversized frame. [Req: Round-Trip Correctness]
  - The `n == FRAME_SAMPLES` check was already present from 2.2 (structural, no new RED possible — same category as 2.3/2.5). Two triangulated cases: an oversized (40 ms/1920-sample) hand-built TOC-byte packet is rejected by `opus_rs`'s own `frame_size < decoded_total` guard before touching the buffer (proves "not an overrun"); an undersized (10 ms/480-sample) packet decodes `Ok` at the `opus_rs` layer but is rejected by the adapter's own sample-count check — this is the specific case that check exists for. The oversized case required a hand-built TOC byte (RFC 6716 §3.1 Table 2, SILK-only/NB/40ms = config 2) because `opus_rs`'s automatic mode selection at 48 kHz/Voip never produces a >20 ms packet through the encoder itself (fullband forces Hybrid, which only supports 10/20 ms) — confirmed empirically after two failed encoder-based attempts.

## Phase 3: Loss Policy & Instrumentation (D3, pure logic, both branches)

- [ ] 3.1 RED→GREEN: pure table test + impl for `plan_frame(delta, consecutive_concealed) -> FrameAction` in `codec.rs`, covering all D3 rows incl. wraparound and per-sender reset.
- [ ] 3.2 RED→GREEN: test + impl of a `LossStats` counter struct (`frames_received`, `frames_concealed`, `frames_gap_silenced`, `frames_decode_failed`, `frames_late_dropped`) incrementing exactly once per classified frame — 10-frame/3-missing scenario. [Req: Loss and Concealment Instrumentation — scenario 1]
- [ ] 3.3 RED→GREEN: test that a missing-frame sequence routes through `conceal()` (2.6) and returns a frame without error. [Req: PLC-Only Concealment — scenario "Missing frame triggers PLC"]
- [ ] 3.4 RED→GREEN: test + impl `loss_rate() = frames_concealed / total`. [Req: Loss and Concealment Instrumentation — scenario 2]

## Phase 4: Panic Safety (D4, codec.rs only)

- [ ] 4.1 RED: test using a test-only panicking stub (crafting a real `opus-rs`-panicking input is unverified per D0/D2) proving a `catch_unwind(AssertUnwindSafe(..))` wrapper catches and maps to `anyhow::Error`. GREEN: wrap `VoiceDecoder::decode`/`conceal` internally in `codec.rs`. Note: eviction-on-panic into the sender map is #32's integration responsibility (out of this change's file scope); contains D0 outcome C. (automated)

## Phase 5: macOS Entitlement Verification

- [ ] 5.1 RED→GREEN: static plist-parse test confirming `Entitlements.plist` (1.2) carries all 3 keys. [Req: Entitlements File Present]
- [ ] 5.2 RED→GREEN: static JSON test confirming `tauri.conf.json` (1.4) wiring. [Req: Bundle Config References Entitlements]
- [ ] 5.3 Build a macOS-only unsigned bundle: `tauri build --bundles app --target aarch64-apple-darwin` (never `targets: "all"` — panics the Linux AppImage stage per research C10/design build note). Inspect `Entropy.app/Contents/Info.plist` via `plutil -p` for `NSMicrophoneUsageDescription`, and `codesign -d --entitlements - Entropy.app` for `device.audio-input`. [Req: Microphone Usage Description Configured — scenario 2] (local build + static check, no Developer ID)
- [ ] 5.4 Record as DEFERRED, not tested here: real TCC prompt behavior and actual audio capture under a signed+notarized build — release gate in a later change requiring Apple Developer ID. Do not write a test claiming this coverage. [Req: Microphone Capture Succeeds Under Hardened Runtime — both scenarios] (deferred)

## Phase 6: Cross-Change Follow-Up (record only)

- [ ] 6.1 Persist a follow-up note (e.g. `mem_save` topic `sdd/voice-mvp-client/design-followup`, type `decision`) that design #32 (`sdd/voice-mvp-client/design`) needs amending to record the f32 ringbuf/mixer decision (supersedes its i16 decision). Does not edit design #32 or any #32-owned file.
- [ ] 6.2 Optional, non-blocking: add `src-tauri/benches/codec_latency.rs`, a Criterion bench timing single `encode()`/`decode()`/`conceal()` calls under synthetic loss — closes the design's carried-open latency risk. Not required for spec coverage; run once Phase 2 lands.
