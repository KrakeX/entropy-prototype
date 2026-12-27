# Design: Client Opus Codec Dependency + macOS Microphone Entitlements

Implements proposal `sdd/client-codec-packaging/proposal` (engram #470) on evidence
`sdd/client-codec-packaging/research` rev 2 (#465). Designs **within** the validated client
voice design #32 (`sdd/voice-mvp-client/design`), except where verified crate facts override it
(see _Supersedes #32_). Scope is the codec dependency and the macOS entitlement wiring only.

**Corrected 2026-09-15 by D0 result (engram #483):** two of the three originally assumed API gaps (no bitrate control, no PLC entry point) did not exist as stated — see the "D0 result" section below.

## Verified `opus-rs` API (docs.rs, accessed 2026-09-15)

```rust
pub struct OpusEncoder;   // NOT `Encoder` — does not mirror libopus naming
impl OpusEncoder {
    pub fn new(sampling_rate: i32, channels: usize, application: Application) -> Result<Self, &'static str>;
    pub fn enable_hybrid_mode(&mut self) -> Result<(), &'static str>;
    pub fn encode(&mut self, input: &[f32], frame_size: usize, output: &mut [u8]) -> Result<usize, &'static str>;
}
pub struct OpusDecoder;
impl OpusDecoder {
    pub fn new(sampling_rate: i32, channels: usize) -> Result<Self, &'static str>;
    pub fn decode(&mut self, input: &[u8], frame_size: usize, output: &mut [f32]) -> Result<usize, &'static str>;
    pub hybrid_skip_celt: bool;   // public field
}
```

Both types are **`Send + Sync`**, so they live inside `tokio::spawn`ed tasks with no
dedicated-thread topology change. **Audio is `f32` only — the crate exposes no `i16` API.**

**Documentation caveat, applied throughout.** docs.rs reports **1.68% of the crate documented**.
Absence from the documented surface is _not_ proof of absence in the code. Every "not visible"
statement below means exactly that and nothing stronger.

**Verified precondition (clear).** #32's Phase 0 blocker is satisfied on disk: `entropy-protocol`
exposes `VoiceHeader::encoded_len()` (= 62), `MAX_VOICE_PACKET_SIZE = 1400`,
`MAX_VOICE_PAYLOAD_SIZE = MAX_VOICE_PACKET_SIZE - 62` (1338), and a test asserting a bare-Opus
payload with no GCM nonce/tag. Buffers derive from `encoded_len()`; **1338 is never hardcoded**.

## D0 result: packet-loss concealment is invocable (RESOLVED, engram #483)

**Resolved 2026-09-15.** The original gate asked whether PLC could be invoked at all. It can — but not via an empty slice.

`decode(&[], 960, &mut out)` returns `Err("Input packet empty")` unconditionally (`lib.rs:1167-1169`), frozen as regression test `d0_plc_probe_frozen_regression`. But `decode(&[toc], 960, &mut out)` — a 1-byte TOC-only packet, decoder primed with a prior real frame — returns `Ok(960)` and genuinely dispatches into SILK/CELT concealment via `FLAG_PACKET_LOST` (`lib.rs:1371, 1454-1471, 1626-1642`). **`conceal()` must call `decode` with a synthesized 1-byte TOC packet (the last received frame's TOC byte), never an empty slice.**

This also resolves the encoder-side rate-control question (D2): `OpusEncoder::bitrate_bps` is a public field (`lib.rs:104`), defaults to 64000 (`lib.rs:398`), clamped `[500, 3_000_000]` (`lib.rs:489`). The 160-byte output-buffer hack is unnecessary — see revised D2.

**FEC gap restated as plumbing, not absence.** The encoder can request FEC (`use_inband_fec`, `packet_loss_perc`, wired at `lib.rs:640-643`), and the SILK decoder already contains the LBRR decode machinery (`silk/decode_frame.rs:12,29-30`; `silk/decoder_structs.rs:69-70`; `silk/dec_api.rs:143`). But `decode_fec` does not exist anywhere in the crate and the public `decode()` only ever passes `0` or `FLAG_PACKET_LOST` — never `FLAG_DECODE_LBRR`. The LBRR path is present internally but unreachable from the public API: a wiring gap, smaller in scope than the originally assumed "no FEC API" finding, and still out of scope for this MVP (proposal #470).

## Architecture Decisions

### D1 — `opus-rs` behind an adapter

`src-tauri/src/voice/codec.rs` is the only module naming `opus-rs` types. Pin `opus-rs = "=0.1.33"`.

| Option                             | Tradeoff                                                            | Decision                |
| ---------------------------------- | ------------------------------------------------------------------- | ----------------------- |
| Adapter module                     | One file absorbs pre-1.0 churn and a possible `unsafe-libopus` swap | **Chosen**              |
| Call `opus-rs` directly from tasks | Spreads a 1.68%-documented pre-1.0 API across 3 call sites          | Rejected                |
| `unsafe-libopus`                   | Demonstrated IETF-vector conformance; unmaintained ~22 months       | Named fallback (D0 B/C) |

The exact-equals pin is doubly load-bearing: 0.1.33 is the release that _hardened decoder panic
surfaces_ (research S9), so pinning lower reintroduces known panics on malformed input.

**Error mapping.** Constructors and both hot-path calls return `Result<_, &'static str>`.
`&'static str` does **not** implement `std::error::Error`, so `?` cannot convert it into
`anyhow::Error`. The adapter maps every call with `.map_err(anyhow::Error::msg)` — `Error::msg`
accepts any `Display + Debug + Send + Sync + 'static` — then adds `.context(..)`. No `&'static str`
crosses the adapter boundary; callers only ever see `anyhow::Error`. (`thiserror` is already a
dependency if a typed `CodecError` is later preferred; not needed for the MVP.)

### D2 — Fixed parameters, using `bitrate_bps` for real rate control

`OpusEncoder::new(48_000, 1, Application::Voip)`; `OpusDecoder::new(48_000, 1)`;
`frame_size = 960` (20 ms mono @ 48 kHz).

**`bitrate_bps` is a public field on `OpusEncoder`** (`lib.rs:104`), defaulting to 64000 (`lib.rs:398`) — already the target — clamped `[500, 3_000_000]` (`lib.rs:489`) and consumed by internal rate math (`lib.rs:507, 574`). Set it explicitly at construction rather than relying on the default, so the target survives a future crate upgrade that changes it.

- **Encode output buffer = `MAX_VOICE_PAYLOAD_SIZE` (1338 bytes)**, sized at the wire budget as a pure MTU guard — not a rate-control mechanism. `bitrate_bps` is the rate control; the buffer only prevents the encoder from ever writing past the wire limit. A startup assertion checks the buffer size against `MAX_VOICE_PACKET_SIZE - header.encoded_len()`, derived, never a literal 1338.
- **Decode** passes `frame_size = 960` with a 960-sample `f32` output. A packet carrying a longer
  frame than the buffer admits returns `Err` rather than overrunning; it is dropped and routed
  through D3. Any success returning `!= 960` samples is also rejected.
- **DTX is not a configuration risk.** No DTX toggle appears in the documented surface, which
  matches the desired behavior: DTX-suppressed frames are indistinguishable from packet loss at the
  receiver (the header carries no DTX marker) and would corrupt the mandated loss instrumentation.
- `enable_hybrid_mode()` and `hybrid_skip_celt` are left at their defaults. Hybrid mode is not
  required at 48 kHz mono voice and changing it would alter decoder behavior D0 characterized.

### D3 — Loss handling: concealment via TOC-only decode, never FEC

FEC is unusable end-to-end (D0 result: decoder can't consume it), so `decode_fec` is never requested and **no code path may imply recovery**. `conceal()` calls `decode()` with a synthesized 1-byte TOC-only packet (the last received frame's TOC byte) — confirmed by D0 to dispatch real SILK/CELT concealment, not an empty-slice call. Gap handling is **gap-triggered, not timer-triggered**: a gap is noticed when a _later_ packet arrives with `delta > 1` — no fourth task and no per-sender playout clock.

| Condition                                | Action                                                               | Counter                |
| ---------------------------------------- | -------------------------------------------------------------------- | ---------------------- |
| `delta == 1`                             | decode normally                                                      | `frames_received`      |
| `delta > 1`, `consecutive_concealed < 3` | one `conceal()` per missing frame → 960-sample f32 frame             | `frames_concealed`     |
| `consecutive_concealed >= 3`             | 960 samples of silence, resync `highest_seen` to the arriving packet | `frames_gap_silenced`  |
| decode fails / `conceal()` unavailable   | treat as lost: conceal, else silence; never tear down the session    | `frames_decode_failed` |
| late beyond `REORDER_WINDOW`             | drop, touch no decoder state (#32 unchanged)                         | `frames_late_dropped`  |

D0 confirmed outcome A (concealment works), so the `Conceal` row is expected to fire on nearly every gap; `frames_gap_silenced` should stay near zero in normal operation, and rising counts are the signal that concealment is failing in production.

The 3-frame (60 ms) cap exists because PLC quality collapses past ~60–80 ms and because an uncapped
path would conceal continuously for a departed sender until the 5 s idle GC evicts it. Concealed
frames are shaped identically to real frames, so mixer and ringbuf cadence are untouched.

**Accepted, documented degradation.** Only gaps revealed inside the 2-frame/40 ms pre-roll can be
concealed; a longer gap has already drained the pre-roll and underruns to silence via #32's
existing playback policy. This is the direct consequence of the proposal's rejection of
jitter-buffer depth as loss compensation — that rejection stands and is not reopened here.

**Instrumentation.** Per-sender counters emitted as a Tauri `voice://stats` event on the GC
interval branch **already present** in #32's `select!` — no new timer, no new task.

### D4 — A decoder panic degrades to eviction, never to a dead session

Packets are attacker-influenced (`sender_id` is unauthenticated per #32's accepted risk) and 0.1.33
only _hardened_ panic surfaces rather than proving their absence. Each per-packet decode runs inside
`catch_unwind(AssertUnwindSafe(..))`; on panic the task evicts that sender's map entry and continues.
#32's lazy per-sender creation with fresh jitter state already handles the recreate, so this reuses
existing lifecycle machinery. Without it, one malformed packet kills the recv task and voice dies
silently. This also contains D0 outcome C.

### D5 — Entitlement vs Info.plist: two files, two mechanisms

This is the precision the fix depends on.

| Key                                                      | File                           | Consumed by                     | Purpose                              |
| -------------------------------------------------------- | ------------------------------ | ------------------------------- | ------------------------------------ |
| `com.apple.security.device.audio-input`                  | `src-tauri/Entitlements.plist` | `codesign`                      | Fixes silent TCC mic denial          |
| `com.apple.security.cs.allow-jit`                        | `src-tauri/Entitlements.plist` | `codesign`                      | WebView JS JIT                       |
| `com.apple.security.cs.allow-unsigned-executable-memory` | `src-tauri/Entitlements.plist` | `codesign`                      | WebView                              |
| `NSMicrophoneUsageDescription`                           | `src-tauri/Info.plist`         | bundler → `Contents/Info.plist` | **Not an entitlement** — prompt text |

`tauri.conf.json > bundle > macOS` gains `entitlements: "Entitlements.plist"` and
`minimumSystemVersion: "10.15"` (Tauri 2's own floor, pinned explicitly rather than inherited).
**`com.apple.security.app-sandbox` is deliberately absent**: enabling the sandbox would additionally
require network/file entitlements for the QUIC and UDP paths, which is out of scope. Confirm the
Info.plist merge mechanism against the pinned Tauri 2 version before implementing.

## Supersedes #32: the pipeline is f32, not i16

`opus-rs` has no `i16` API, so #32's i16 decision is overridden **by evidence, not by preference**.

| #32 decision                   | Replacement                               | Why                                                                          |
| ------------------------------ | ----------------------------------------- | ---------------------------------------------------------------------------- |
| `decode(..) -> Vec<i16>`       | `f32`                                     | The crate offers nothing else                                                |
| ringbuf of `960 i16`           | ringbuf of `960 f32`                      | 3840 B/frame vs 1920 B; 10 frames = 38 KB, trivial                           |
| mixer sums `i32`, clamps `i16` | mixer sums `f32`, clamps to `[-1.0, 1.0]` | Same reviewed semantics — sum then hard-clip — in a different numeric domain |

**Chosen: an f32 mixer end-to-end**, with the single conversion pushed to the cpal device boundary,
where cpal's `SampleFormat` already forces one. Rejected alternative: keep #32's i16 mixer and
convert f32→i16 after decode and i16→f32 before encode — that adds two conversions per frame and
double-quantizes audio that is f32 at both ends. On macOS CoreAudio, cpal's native format is f32,
so the primary target ends up with **zero** conversions.

The existing `codec.rs` stubs (`encode_frame(&[f32])`, `decode_frame(..) -> Vec<f32>`) were
therefore already correct and keep their sample type.

**Action required outside this change: #32 must be amended** to record the f32 ringbuf/mixer
decision. This change does not edit #32.

## Data Flow (delta only — #32's topology is unchanged)

```
mic → [cpal capture thread] --crossbeam(f32)--> [encode+send task]
                                                 └─ VoiceEncoder → ≤160 B → UDP
UDP → [recv+decode+mix task, tokio::select!]
        ├─ recv_from → plan_frame(delta, consec) → Decode | Conceal | Silence | DropLate
        │                                             └─ catch_unwind → panic ⇒ evict sender
        ├─ interval tick → GC sweep + emit voice://stats   ← reuses #32's existing branch
        └─ shutdown → graceful break                       ← #32 unchanged
```

## File Changes

| File                           | Action | Description                                                      |
| ------------------------------ | ------ | ---------------------------------------------------------------- |
| `src-tauri/Cargo.toml`         | Modify | Replace commented `audiopus` (L28) with `opus-rs = "=0.1.33"`    |
| `src-tauri/src/voice/codec.rs` | Modify | Adapter + pure `plan_frame`; replaces `todo!()` stubs, keeps f32 |
| `src-tauri/Entitlements.plist` | Create | 3 code-signature entitlements (D5)                               |
| `src-tauri/Info.plist`         | Create | `NSMicrophoneUsageDescription` only                              |
| `src-tauri/tauri.conf.json`    | Modify | Add `bundle.macOS.{entitlements,minimumSystemVersion}`           |

## Interfaces

```rust
pub const SAMPLE_RATE_HZ: i32 = 48_000;
pub const CHANNELS: usize = 1;
pub const FRAME_SAMPLES: usize = 960;        // 20 ms mono @ 48 kHz
/// Wire-limit guard only — actual rate control is `OpusEncoder::bitrate_bps` (D2), set explicitly
/// to 64_000 at construction. This buffer just prevents the encoder writing past the MTU budget.
pub const MAX_ENCODED_BYTES: usize = 1338; // MAX_VOICE_PAYLOAD_SIZE
pub const MAX_CONSECUTIVE_CONCEALED: u32 = 3;

pub struct VoiceEncoder { /* OpusEncoder + reused [u8; MAX_ENCODED_BYTES] scratch */ }
impl VoiceEncoder {
    /// Asserts MAX_ENCODED_BYTES <= MAX_VOICE_PACKET_SIZE - header.encoded_len().
    pub fn new(max_payload: usize) -> anyhow::Result<Self>;
    /// Borrows the internal scratch: no per-frame allocation in the 50 Hz hot path.
    pub fn encode(&mut self, pcm: &[f32; FRAME_SAMPLES]) -> anyhow::Result<&[u8]>;
}

pub struct VoiceDecoder { /* OpusDecoder */ }
impl VoiceDecoder {
    pub fn decode(&mut self, pkt: &[u8], out: &mut [f32; FRAME_SAMPLES]) -> anyhow::Result<()>;
    /// Packet-loss concealment. NEVER FEC — no lost packet is recovered.
    /// Internally calls `decode()` with a synthesized 1-byte TOC-only packet (the last
    /// received frame's TOC byte), confirmed by D0 (engram #483) to dispatch real
    /// SILK/CELT concealment via `FLAG_PACKET_LOST`.
    pub fn conceal(&mut self, out: &mut [f32; FRAME_SAMPLES]) -> anyhow::Result<()>;
}

/// Pure and decoder-free, so the loss policy is unit-testable without audio hardware.
pub enum FrameAction { Decode, Conceal, Silence, DropLate }
pub fn plan_frame(delta: i32, consecutive_concealed: u32) -> FrameAction;
```

## Testing Strategy

Design #32 carries a **user-approved Strict-TDD exception**: cpal I/O paths are manual/smoke-tested
for the MVP while pure functions keep automated tests. That exception is inherited unchanged.

| Tier                     | What                                                                                                                                                    | How                                                                                    |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| **D0 characterization**  | `decode(&[], 960, &mut out)` → conceals / errors / panics                                                                                               | One-off experiment, then frozen as a regression test asserting the observed behavior   |
| Automated (`cargo test`) | f32 encode→decode round-trip at fixed params (RMS tolerance, not bit-exact — lossy codec)                                                               | unit                                                                                   |
| Automated                | `MAX_ENCODED_BYTES <= MAX_VOICE_PACKET_SIZE - encoded_len()`, derived not literal                                                                       | unit                                                                                   |
| Automated                | decode rejects results `!= 960` samples, and oversized frames error rather than overrun                                                                 | unit                                                                                   |
| Automated                | `plan_frame` gap/cap/resync table, incl. wraparound and per-sender reset                                                                                | pure table test                                                                        |
| Automated                | counters increment exactly once per classified frame                                                                                                    | unit                                                                                   |
| Automated                | adapter surfaces `anyhow::Error`, never `&'static str`                                                                                                  | compile-level + unit                                                                   |
| Local bundle check       | `plutil -p Entropy.app/Contents/Info.plist` shows `NSMicrophoneUsageDescription`; `codesign -d --entitlements - Entropy.app` shows `device.audio-input` | macOS-only build, **no Developer ID needed** (ad-hoc signature)                        |
| **Deferred**             | TCC prompt actually appears and audio is actually captured under hardened runtime + notarization                                                        | Requires Apple Developer ID — **out of scope**; release gate on the first signed build |
| Manual/smoke             | real mic → encode → decode → speaker                                                                                                                    | #32 exception, unchanged                                                               |

Entitlement _presence_ is verifiable locally today; only its _effect_ is deferred. Do not invent a
test for the deferred tier.

**Build note.** `tauri.conf.json` has `targets: "all"` with `bundle.icon: []`, which panics the
Linux AppImage stage (research C10). Run the bundle check with a macOS-only target. Fixing
`bundle.icon` is explicitly out of scope per the proposal.

## Tension with design #32

1. **PCM sample type — resolved against #32 by evidence.** See _Supersedes #32_. The crate is f32
   only; #32's i16 ringbuf/mixer must be amended. This is the one decision of #32's that this
   change overrides, and it does so because the alternative does not exist, not because the
   reasoning was weak.
2. **`audiopus` toolchain step is retired.** #32's rollout requires verifying libopus + autoconf
   before Opus work. `opus-rs` is pure Rust, so that step no longer applies and should be struck.
3. **Malformed-frame policy is extended, not contradicted.** #32 says a malformed frame is logged
   and dropped. D3 keeps the drop and additionally routes it through concealment, since a frame
   that cannot be decoded is functionally a lost frame at playout.
4. **Stale doc comment.** `voice/udp_client.rs` still documents
   `[4B peer_id][4B seq][encrypted opus]`, contradicting the frozen contract. Not this change's
   file (#32 Phase 0 owns it); noted as a hazard only.

Every other load-bearing #32 decision is preserved: the `select!` structure, cpal thread ownership,
the single `connect()`-ed socket, single QUIC `RecvStream` ownership, and the jitter-buffer rules.

## Threat Matrix

**N/A** — this change introduces no routing, shell command, subprocess, VCS/PR automation,
executable-file classification, or process-integration boundary.

Security note (not a matrix row): `allow-jit` and `allow-unsigned-executable-memory` deliberately
relax hardened-runtime memory protections. They are required by WKWebView, are scoped to this
bundle, and are unrelated to the microphone entitlement.

## Migration / Rollout

No migration; no persistent state. Codec and entitlements revert independently — reverting the
entitlement reintroduces the silent-mic defect.

## Open Questions

- [x] **D0 resolved (engram #483).** Concealment is invocable via a TOC-only packet; see the D0 result section above.
- [ ] **Carried open risk (do not block).** No per-20 ms-frame latency figure (p50/p99/p999) exists
      for `opus-rs`; its only public benchmark is a Criterion aggregate over a 500 ms/20-sample
      window. The user chose to proceed without a spike. **Closure path:** an in-repo `cargo bench`
      timing single `encode()`/`decode()`/`conceal()` calls on target hardware under synthetic loss,
      run once the adapter exists. **Escalation trigger:** if p999 approaches the 20 ms frame
      budget, move encode/decode to `spawn_blocking`.
- [x] **Bitrate CTL resolved (engram #483).** `bitrate_bps` is a public field, default 64000; see revised D2.
- [ ] Whether audio quality at the `bitrate_bps` ceiling is acceptable. Measure alongside the
      latency bench now that the buffer is no longer the rate-control mechanism.
- [ ] Confirm Tauri 2's `src-tauri/Info.plist` merge mechanism for the pinned version.
