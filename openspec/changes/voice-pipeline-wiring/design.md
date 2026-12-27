---
name: sdd/voice-pipeline-wiring/design
project: entropy-desktop-app
---

# Design: Voice Pipeline Wiring — First Live Two-Device Call

Implements `sdd/voice-pipeline-wiring/proposal` on `exploration.md` + `research.md`. Builds **inside** the validated architecture of #32 (`sdd/voice-mvp-client/design`) and #473 (`sdd/client-codec-packaging/design`) — those are binding, not reopened. This design decides only what they left open plus the sequencing the proposal scoped (S1–S4).

## Evidence corrections to the research envelope (verified on disk, 2026-09-15)

| Research claim                                | Verified reality                                                                                                                                                                                                                                                                                                     | Source                                                                    |
| --------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| C1 "cpal 0.18.2 pinned"                       | **cpal is `0.15` in `Cargo.toml`, resolved `0.15.3` in `Cargo.lock`.** Nothing in this change bumps it.                                                                                                                                                                                                              | `src-tauri/Cargo.toml:27`, `Cargo.lock:567`                               |
| C5 "`Stream: Send + Sync` since 0.17"         | **Does not apply at 0.15.3.** The only `unsafe impl` is `Sync for StreamInner` in the ALSA host; no `impl Send for Stream` anywhere. #32's "own streams on dedicated threads, keep only `Send` handles in `VoiceSession`" is therefore _load-bearing_, not belt-and-braces.                                          | `cpal-0.15.3/src/host/alsa/mod.rs:536`                                    |
| C9 "PulseAudio/PipeWire need a cargo feature" | **Half wrong: no PulseAudio or PipeWire backend exists in cpal 0.15.3 at all.** Unix deps are `alsa` (non-optional, always compiled) and `jack` (optional). `[features]` contains only `asio` and `oboe-shared-stdcxx`.                                                                                              | `cpal-0.15.3/Cargo.toml:63-95`                                            |
| "silence packet payload requirements unknown" | **SFU never reads the payload.** `handle_packet` parses only `header.channel_id`/`header.sender_id`, calls `update_participant_addr`, then relays the original bytes. `VoicePacket::from_bytes` accepts a zero-length payload (`data[4+header_len..]`). The protocol already has `VoiceFlags::is_silence()` (bit 0). | `voice_router.rs:86-150`, `entropy-protocol/src/voice.rs:129-148,196-215` |

## Architecture Decisions

### D1 — Linux audio backend: ALSA-only, routed through the ALSA `default` PCM. Do **not** add the `jack` feature.

| Option                                                                  | Tradeoff                                                                                                                                                                                                                                                                                                              | Decision                |
| ----------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------- |
| cpal default (ALSA compiled in, open `default_input_device()`)          | On Linux, cpal's `default_*_device()` returns the PCM literally named `"default"`. PulseAudio and PipeWire each install an ALSA client plugin that _owns_ `default`, so an ALSA-native client transparently routes through the running sound server — including PipeWire-default distros. No feature, no code branch. | **Chosen**              |
| Add `cpal/jack`                                                         | JACK is not the desktop default anywhere in the target audience; the feature pulls `jack 0.11` + a libjack link-time dependency that breaks builds on machines with no JACK installed. Solves nothing PipeWire does not already solve.                                                                                | Rejected                |
| "Enable the pulseaudio/pipewire feature" (research C9's implied action) | **Not actionable — that feature does not exist in cpal 0.15.3.** Recording this explicitly so nobody re-opens it as an unfinished task.                                                                                                                                                                               | Rejected (non-existent) |
| Bump cpal to get a native backend                                       | Out of scope; would invalidate #32's `!Send` stream analysis and the pinned lockfile.                                                                                                                                                                                                                                 | Deferred                |

**Hard implementation consequence:** capture/playback MUST use `Host::default_input_device()` / `default_output_device()`, and MUST NOT pick a device by iterating `devices()` and matching an `hw:` name. Opening `hw:X,Y` directly takes exclusive control of the card and will fail or steal audio on a PipeWire/Pulse desktop. This is the whole of the Linux backend strategy.

### D2 — RT→async handoff: a wait-free SPSC sample ring with **no wakeup at all**; the async side polls on its own clock.

The real problem is not "which queue" — it is that every wakeup primitive available to an async consumer (`tokio::sync::mpsc::try_send`, `Notify`, `crossbeam-channel::try_send`) performs a waker call from inside the RT callback, which can allocate, take a `Mutex`, or issue an `eventfd` write syscall to unpark a Tokio worker. Since voice is isochronous at exactly 50 Hz, the consumer does not need to be told anything.

| Option                                                                                                                                                      | Tradeoff                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Decision                                                                                               |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ |
| `ringbuf` heap SPSC, `f32` samples, allocated once at `start()`, `push_slice`/`pop_slice`; **no waker**; async side drains on `tokio::time::interval(5 ms)` | Callback does only relaxed/acquire-release atomic index updates on a preallocated buffer: no lock, no allocation, no syscall, no waker — the strongest possible reading of the proposal's "nothing blocks, locks, or allocates inside the cpal callback". Cost: ≤5 ms added latency, negligible against a 20 ms frame and internet RTT. Drift between the device clock and the Tokio timer self-corrects because each tick drains _all_ whole frames available, not exactly one. | **Chosen** (`ringbuf = "0.4"`)                                                                         |
| `tokio::sync::mpsc` bounded + `try_send` from the callback                                                                                                  | Simplest to write, and it is what most Tauri+cpal code does. Rejected: `try_send` wakes the receiver from the RT thread (potential unpark syscall), and Tokio's mpsc block list is not allocation-free by construction.                                                                                                                                                                                                                                                          | Rejected                                                                                               |
| `crossbeam-channel` bounded + `try_send` (already transitively in `Cargo.lock` 0.5.15)                                                                      | Free build-wise, but `SyncWaker::notify()` takes a `Mutex` whenever a receiver is parked, and the consumer's `recv()` is blocking, so it needs `spawn_blocking` to live next to Tokio. Rejected on both counts.                                                                                                                                                                                                                                                                  | Rejected                                                                                               |
| `rtrb = "0.3"`                                                                                                                                              | Same wait-free SPSC guarantee, smaller API surface.                                                                                                                                                                                                                                                                                                                                                                                                                              | **Named fallback** if `ringbuf` 0.4's `Split`/`Producer`/`Consumer` trait-import churn proves painful. |

**Sample granularity, not frame granularity.** cpal delivers arbitrary buffer lengths; a frame-shaped queue would need reframing inside the callback. Rings carry raw mono `f32`:

- **Capture**: callback downmixes to mono by **averaging across channels** (not "take channel 0" — several USB headsets put the mic on channel 1) and `push_slice`es. On a full ring it drops the excess and bumps an `AtomicU64` counter. Capacity = 10 frames = 9600 samples.
- **Playback**: callback `pop_slice`es and **fills any shortfall with `0.0`** (underrun ⇒ silence, never a stale repeat), duplicating each mono sample across the output channel count. Capacity = 10 frames.

Both rings are split at `VoiceSession::start()`; the producer/consumer half that lives in the callback is moved into the cpal closure, the other half into the Tokio task. Nothing `!Send` crosses an `.await`, per #32.

### D3 — Sample-rate negotiation: defensive on every platform, because the failure mode is only confirmed on one.

Research C8 confirms `StreamConfigNotSupported` on Windows/WASAPI only; macOS CoreAudio and Linux ALSA are **not verified** (see Carried Risks). The design is written so the answer does not matter:

```rust
// capture.rs / playback.rs — identical shape both directions
const TARGET: SampleRate = SampleRate(48_000);
let cfg = device.supported_input_configs()?                    // cpal 0.15.3 DeviceTrait
    .filter(|r| r.sample_format() == SampleFormat::F32)
    .filter_map(|r| r.try_with_sample_rate(TARGET))            // None if 48k outside [min,max]
    .min_by_key(|c| c.channels())                              // prefer mono/fewest channels
    .ok_or_else(|| anyhow!("device has no f32 config supporting 48 kHz"))?;
```

`try_with_sample_rate` (non-panicking; `with_sample_rate` panics) returns `None` rather than relying on the backend to reject a bad rate, so we never _construct_ a mismatched config. Failure is an explicit, user-visible `anyhow` error at join time — never a silently resampled or silently wrong-pitch stream. Resampling (`rubato`/`fixed-resample`) is the **named exit** if a target device turns out to have no 48 kHz f32 config; it is not built now.

### D4 — Bootstrap and keepalive packets: header-only, `is_silence` set, **empty payload**.

`voice_router.rs` proves the SFU needs only a parseable header from that sender's socket to learn its address. But it relays bytes verbatim, so the packet also lands on every peer's decoder — which is why the payload must not be Opus-shaped garbage and must not be a real encoded silent frame either (that would cost an encoder call and add a decodable frame to the peer's playout for no benefit).

| Property          | Value                                                                                                                                                                                                                                                                                                                                                                              |
| ----------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Payload           | `Vec::new()` — zero bytes. Accepted by `VoicePacket::from_bytes` (payload slice may be empty) and by the SFU.                                                                                                                                                                                                                                                                      |
| Flags             | `VoiceFlags::empty().with_silence()` — the protocol's own bit 0, already used this way in the SFU's own test.                                                                                                                                                                                                                                                                      |
| Sequence          | Consumes the session's normal monotonic counter, so a receiver's `delta` arithmetic stays consistent.                                                                                                                                                                                                                                                                              |
| Receiver rule     | **Check `header.flags.is_silence()` before anything else and `continue`.** Never hand an empty payload to `VoiceDecoder::decode` — `opus_rs::decode` takes a required `&[u8]`, and an empty slice is exactly #473's D0 concealment probe, not an audio frame.                                                                                                                      |
| Join trigger      | Sent **once, immediately** after `JoinedChannel` is received and `VoiceSession::start()` returns — before the capture stream has produced a single frame. This is the load-bearing step from the proposal.                                                                                                                                                                         |
| Keepalive trigger | A `tokio::time::interval(18 s)` branch in the send task's `select!`. It fires **only if no voice packet has been sent since the previous tick** (tracked by a `last_sent_at: Instant` the send path updates), so a talking user never emits redundant keepalives. 18 s sits inside the proposal's 15–25 s window and well under RFC 4787's 2-minute MUST floor (research C11/C12). |

### D5 — `VoiceSession` shape and lifecycle

```rust
// src-tauri/src/voice/session.rs (new)
pub struct VoiceSession {
    pub channel_id: entropy_protocol::types::ChannelId,  // real UUID newtype, not the String alias
    pub self_id: entropy_protocol::types::UserId,        // must equal the Hello user_id — see Open Questions
    socket: Arc<tokio::net::UdpSocket>,                  // bound 0.0.0.0:0, connect()-ed to node:7700 (#32)
    capture_stream_thread: std::thread::JoinHandle<()>,  // owns cpal::Stream; !Send never escapes
    playback_stream_thread: std::thread::JoinHandle<()>,
    stream_stop: Arc<AtomicBool>,                        // both cpal threads park on this
    send_task: tokio::task::JoinHandle<()>,
    recv_task: tokio::task::JoinHandle<()>,
    shutdown_tx: tokio::sync::mpsc::Sender<()>,          // #32's PRIMARY teardown, not abort()
}
impl VoiceSession {
    pub async fn start(node_ip: &str, port_udp: u16, channel_id: ChannelId, self_id: UserId)
        -> anyhow::Result<Self>;   // partial-start cleanup per #32: any failure drops everything already opened
    pub async fn stop(self) -> anyhow::Result<()>;      // by value: handles cannot be reused
}
```

Every field is `Send`. The two `cpal::Stream`s are constructed, held, and dropped **entirely on their own `std::thread`**, which is what makes this compile at cpal 0.15.3 where `Stream` is not `Send` (see Evidence table).

**Storage**: `AppState` gains `pub voice_session: Arc<tokio::sync::Mutex<Option<VoiceSession>>>` (proposal-specified; `tokio::sync::Mutex` to match the file's existing import, not `std::sync::Mutex`).

**Ordering (verbatim from #32, restated because it is easy to get wrong)**: `start()` is awaited to completion **before** the slot mutex is acquired; the mutex is then held only for the non-awaiting store. Teardown is take-then-`stop().await`, and the slot is emptied before a new session is stored, so two sessions can never co-own the device or socket.

### D6 — `udp_client.rs`: pure framing functions + two `select!` tasks

Delete the stale `[4B peer_id][4B seq][encrypted opus]` doc comment (it is actively wrong, per #473's tension note 4).

```rust
pub fn pack(header: &VoiceHeader, payload: &[u8]) -> Vec<u8>;              // VoicePacket::to_bytes
pub fn unpack(buf: &[u8]) -> Result<(VoiceHeader, Vec<u8>), VoicePacketError>; // VoicePacket::from_bytes
```

Never hand-parse header fields; never hardcode 62 or 1338 — derive from `VoiceHeader::encoded_len()` (#32 clause b/c/d).

**Send task** — `select!` over: (1) `drain_interval.tick()` → pop whole 960-sample frames from the capture ring, `VoiceEncoder::encode`, `pack`, `socket.send`; (2) `keepalive.tick()` → conditional D4 packet; (3) `shutdown_rx`. Send errors are `warn`-logged and the frame dropped — never fatal (#32's UDP policy). A release-mode size check drops any frame exceeding `MAX_VOICE_PACKET_SIZE` before the syscall.

**Recv task** — `select!` over: (1) `socket.recv_from(&mut [0u8; MAX_VOICE_PACKET_SIZE])`; (2) `mix_tick` (D7); (3) `shutdown_rx`. Per packet: `unpack` → drop if `header.sender_id == self_id` → drop if `flags.is_silence()` → lazily create this sender's `VoiceDecoder` → `decode` into a 960 `f32` scratch → stage (D7). Decode failure is `warn`-logged and dropped (#32's Opus policy). **No jitter buffer, no `plan_frame`/`conceal` wiring, no `catch_unwind`, no idle GC** — all four are the proposal's named fast-follow, deliberately absent here.

### D7 — `mixer.rs`: single-frame accumulator, summation, hard clip

`mix_frames(&[Vec<f32>]) -> Vec<f32>` becomes real: element-wise sum into an `f32` accumulator, then `clamp(-1.0, 1.0)` — #473's f32 domain, #32's reviewed sum-then-hard-clip semantics, no AGC, no normalization.

The recv task holds `pending: HashMap<UserId, [f32; 960]>`, at most **one** un-flushed frame per sender. A `tokio::time::interval(20 ms)` branch flushes: mix all pending frames, push the mixed frame into the playback ring, clear. A second frame from the same sender inside one tick **overwrites** (drop-oldest) and bumps a counter.

This is deliberately **not** a jitter buffer: no reorder window, no pre-roll, no adaptive depth, and it never delays a frame waiting for a late one. It adds a bounded ≤20 ms and exists solely so summation is real rather than decorative when three or more people are in the channel. For the two-device G1/G2 acceptance case there is exactly one remote sender and `mix_frames` is an identity.

### D8 — The `String` ↔ `ChannelId` boundary, and the name→UUID derivation

The boundary lives **inside `join_voice_channel`**, exactly as the proposal states. `state.rs`'s `pub type ChannelId = String` is **not** removed (it is the frontend-facing display identity used by `current_voice_channel`); it is renamed in-place to `ChannelIdStr` so it can never again be confused with `entropy_protocol::types::ChannelId`, which `session.rs` and `udp_client.rs` use exclusively.

```rust
// src-tauri/src/voice/naming.rs (new, pure, no I/O — the whole S4 Rust surface)
use uuid::Uuid;                       // Cargo.toml: uuid features += "v5"

/// Derived, never magic: re-computing this expression anywhere reproduces the namespace.
/// Not a frozen literal, so there is no constant to transcribe wrongly.
fn voice_channel_namespace() -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_DNS, b"voice.entropy.chat")
}

/// Trim + Unicode-independent lowercase. Two clients typing the same name agree.
pub fn normalize_channel_name(name: &str) -> String { name.trim().to_lowercase() }

pub fn channel_id_from_name(name: &str) -> entropy_protocol::types::ChannelId {
    entropy_protocol::types::ChannelId::from_uuid(
        Uuid::new_v5(&voice_channel_namespace(), normalize_channel_name(name).as_bytes()),
    )
}
```

**Why a derivation and not a hardcoded namespace literal**: UUID v5 requires _a_ fixed namespace, and a random pasted literal is unauditable and un-reproducible by a second implementation. `NAMESPACE_DNS` over the DNS-shaped label `voice.entropy.chat` is the RFC 4122 §4.3 intended use, is reproducible by anyone with a UUID library, and collides with nothing else. `new_v5` is one SHA-1 over ~34 bytes and runs once per join — the cost of not freezing a literal is nil. A golden unit test pins the derived value so a future edit to the label is a visible test failure, not a silent split-brain where old and new clients derive different channels for the same name.

`join_voice_channel(channel_id: String)` keeps its signature (already registered in `generate_handler!`) and disambiguates its input:

```rust
let cid: entropy_protocol::types::ChannelId = match channel_id.parse() {   // FromStr = UUID parse
    Ok(id) => id,                                     // literal-UUID path → G1
    Err(_)  => voice::naming::channel_id_from_name(&channel_id),  // typed-name path → G2
};
```

One entry point serves both gates; G1 needs no throwaway command. A typo derives a different, empty channel with no error — the accepted MVP failure mode the exploration already named.

### D9 — `JoinedChannel` correlation without a second QUIC reader

`connection.rs:101-117`'s loop is the sole owner of the non-`Clone` `quinn::RecvStream`, so the join command cannot read its own reply. Correlation uses a one-shot slot:

- `AppState` gains `pub pending_join: Arc<Mutex<Option<oneshot::Sender<JoinedChannelMessage>>>>`.
- `connect_to_node` gains an `app: tauri::AppHandle` parameter; it clones `pending_join` + `voice_session` (already `Arc`s) and moves them with `app` into the existing spawned loop. No `Arc<AppState>` restructuring, no third task.
- The loop's `Ok(msg)` arm becomes a `match`: `ServerMessage::JoinedChannel(m)` → take the pending sender, `send(m)`, emit `voice://joined`; everything else keeps today's `debug!`.
- `join_voice_channel` installs the sender, writes `ClientMessage::JoinChannel` via `state.quic_send`, then awaits the receiver under `tokio::time::timeout(5 s)`, returning a real error on timeout instead of hanging.

`signaling/handler.rs` is deleted and `pub mod handler;` removed from `signaling/mod.rs` in S1 — its divergent `ServerMessage` enum is the trap the exploration flagged.

## Data Flow

```
mic ─→ [cpal capture thread, !Send Stream stays here]
          │ wait-free push_slice (no lock/alloc/syscall/waker)
          ▼  ringbuf<f32> 10 frames
       [send task: select!{ drain 5ms | keepalive 18s | shutdown }]
          └─ VoiceEncoder → pack() → UdpSocket.send ──────────→ node:7700
                                                                    │ blind relay
spk ←─ [cpal playback thread]  ←─ ringbuf<f32> ←─ mix_frames ←─ [recv task: select!{
          fill 0.0 on underrun                   sum+clip       recv_from | mix 20ms | shutdown }]
                                                                  ↑ skip self_id, skip is_silence,
                                                                    per-sender VoiceDecoder
QUIC: connect_to_node's EXISTING loop ─→ JoinedChannel ─→ oneshot ─→ join_voice_channel resumes
```

## File Changes

| File                                                                                     | Action    | Slice | Description                                                                                                   |
| ---------------------------------------------------------------------------------------- | --------- | ----- | ------------------------------------------------------------------------------------------------------------- |
| `src-tauri/Cargo.toml`                                                                   | Modify    | S1/S2 | `ringbuf = "0.4"`; `uuid` features `+= ["v5"]`. cpal stays `0.15`.                                            |
| `src-tauri/src/voice/udp_client.rs`                                                      | Modify    | S1    | `pack`/`unpack`; send + recv `select!` tasks; delete the stale wire-format doc comment                        |
| `src-tauri/src/voice/session.rs`                                                         | Create    | S1    | `VoiceSession` (D5): socket, ring splits, thread/task handles, `start`/`stop`                                 |
| `src-tauri/src/state.rs`                                                                 | Modify    | S1    | `voice_session` slot, `pending_join` slot, `ChannelId` → `ChannelIdStr` rename                                |
| `src-tauri/src/signaling/handler.rs`                                                     | Delete    | S1    | Dead divergent enum; drop `pub mod handler;` from `signaling/mod.rs`                                          |
| `src-tauri/src/voice/capture.rs`                                                         | Modify    | S2    | cpal input stream on its own thread, D3 negotiation, mono-average downmix, ring producer                      |
| `src-tauri/src/voice/playback.rs`                                                        | Modify    | S2    | cpal output stream on its own thread, D3 negotiation, ring consumer, `0.0` underrun fill, channel duplication |
| `src-tauri/src/voice/mixer.rs`                                                           | Modify    | S2    | Real `mix_frames` sum + clamp (D7)                                                                            |
| `src-tauri/src/commands/connection.rs`                                                   | Modify    | S3    | `AppHandle` param; extend the existing loop in place to dispatch `JoinedChannel` (D9)                         |
| `src-tauri/src/commands/channels.rs`                                                     | Modify    | S3    | Real `join_voice_channel`/`leave_voice_channel`; D8 boundary; D4 join packet                                  |
| `src-tauri/src/voice/naming.rs`                                                          | Create    | S4    | Pure `channel_id_from_name` / `normalize_channel_name` (D8)                                                   |
| `src-tauri/src/voice/mod.rs`                                                             | Modify    | S1/S4 | Declare `session`, `naming`                                                                                   |
| `src/features/channels/VoiceChannel.svelte`, `ChannelSidebar.svelte`, `src/data/mock.js` | Modify    | S4    | Join-by-typed-name input + `invoke('join_voice_channel', ...)`; listen for `voice://joined`                   |
| `src-tauri/src/voice/codec.rs`                                                           | Untouched | —     | Given dependency (#473/#477), 15/15 green                                                                     |

## Testing Strategy

#32's user-approved Strict-TDD exception is inherited unchanged: cpal I/O paths are manual/smoke only; every pure function is automated.

| Layer       | What                                                                                                                                                       | Approach                                |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------- |
| Unit        | `pack`/`unpack` round-trip; framing overhead equals `VoiceHeader::encoded_len()`, never a literal                                                          | `cargo test` against `entropy_protocol` |
| Unit        | `unpack` rejects truncated/malformed buffers without panicking                                                                                             | table test                              |
| Unit        | `mix_frames`: sum, positive clip, negative clip, empty input, single-frame identity                                                                        | pure table test                         |
| Unit        | `channel_id_from_name` determinism; `"  Competitivo "` == `"competitivo"`; distinct names ⇒ distinct ids; **golden literal pinning the derived namespace** | pure test                               |
| Unit        | A silence packet round-trips with an empty payload and `flags.is_silence() == true`                                                                        | pure test                               |
| Unit        | Keepalive predicate: fires only when `last_sent_at` precedes the tick                                                                                      | pure fn on injected `Instant`           |
| Integration | Local two-process loopback against a running node: both peers hear each other                                                                              | scripted manual, pre-G1                 |
| Manual/G1   | Two devices, two homes, literal UUID, audible both ways; **assert the join-time silence packet leaves before any mic audio** (tcpdump/`trace!`)            | acceptance gate                         |
| Manual/G2   | Same, joining by typed name                                                                                                                                | acceptance gate                         |
| Manual      | PipeWire-default Linux desktop enumerates and opens `default` correctly (validates D1)                                                                     | one real machine, before lock-in        |

## Threat Matrix

**N/A** — this change introduces no routing, shell command, subprocess, VCS/PR automation, executable-file classification, or process-integration boundary.

Security note (not a matrix row): the recv task parses attacker-influenceable UDP from an unauthenticated `sender_id` (#32/#30's explicitly accepted, #28-deferred risk). This MVP slice deliberately omits `catch_unwind` around decode (#473 D4), so a decoder panic kills the recv task and voice dies silently. That is a _known regression against #473's target state_, scoped to the fast-follow, and it is why the fast-follow is named-not-optional.

## Migration / Rollout

No migration, no persisted state, no protocol or server change. Revertible per slice exactly as the proposal states. The `ChannelId` → `ChannelIdStr` rename in `state.rs` is compile-checked and touches only client-internal code.

## Open Questions

- [ ] **`self_id` provenance is unresolved and it is a correctness bug if wrong.** `connect_to_node` generates `let user_id = UserId::new()` at `connection.rs:50` and **drops it** — it is never stored in `AppState`. `VoiceSession.self_id` must be _that exact_ `UserId`, because the SFU keys address-learning and sender-exclusion on it. S1 must persist the Hello `user_id` into `AppState`; generating a fresh one at join time would make the SFU refuse to learn our address (`update_participant_addr` is a no-op for a non-participant) and would break self-echo suppression. Flagged as the highest-value thing for `sdd-tasks` to sequence first.
- [ ] `ringbuf` 0.4's exact `Split`/`Producer`/`Consumer` trait-import surface is not verified here (only `Cargo.lock` was inspected; `ringbuf` is not yet a dependency). If 0.4's API churn is worse than expected, switch to `rtrb = "0.3"` — same wait-free SPSC guarantee, decided in D2, no design change.
- [ ] Whether the frontend should surface a derived-channel-id preview so a typo is visible before joining. Product decision, not architectural.

## Carried Risks

- **cpal sample-rate-mismatch behavior on macOS CoreAudio and Linux ALSA is NOT verified and cannot be verified here without running code on those platforms.** Only Windows/WASAPI's `StreamConfigNotSupported` is confirmed (research C8, GitHub cpal#593). CoreAudio is _anecdotally_ reported to resample silently, which would be a worse failure than an error because it is inaudible until pitch or timing is wrong. **D3 is written to be correct either way**: `try_with_sample_rate` returns `None` instead of constructing a mismatched config, so we never reach the backend's undefined behavior on any platform. The residual risk is only that a device with no 48 kHz f32 config produces a clean join-time error rather than working — an explicit, visible failure, with resampling as the named exit.
- **Cross-home-NAT UDP reachability remains empirically unverified** and is not resolvable by design work (research: per-router timeout data does not exist generically). G1 runs early specifically to surface it before the fast-follow investment.
- **D1 is reasoned from cpal 0.15.3's source plus how PulseAudio/PipeWire ALSA client plugins work — it has not been executed on a PipeWire desktop.** The mechanism (cpal's ALSA host returns the PCM named `"default"`) is verified in source; the plugin interception is standard, well-documented Linux behavior but untested here. The testing table carries a required one-machine validation before lock-in. If it fails, the exit is a device-picker UI, not a cargo feature — no feature exists to enable.
- **N≥3 audio quality is knowingly poor.** D7's 20 ms accumulator has no reorder or timing tolerance; any sender whose packet misses its tick is dropped for that frame. Accepted MVP-only, superseded by the fast-follow jitter buffer.
- **No idle GC in this slice** means a departed sender's `VoiceDecoder` and `pending` entry leak for the life of the session. Bounded by session duration and by the participant count; accepted, fast-follow-owned.
