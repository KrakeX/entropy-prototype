# Tasks: Voice Pipeline Wiring — First Live Two-Device Call

Test runner: `cargo test -p entropy-client <filter>` (or add `--manifest-path src-tauri/Cargo.toml` from repo root). Strict TDD: every automatable scenario gets a RED task before its GREEN task. cpal I/O paths inherit #32's approved manual/smoke exception (Testing Strategy table) — never faked as automated.

**SPEC/DESIGN CONFLICT RESOLVED 2026-09-15 (user decision)**: `design.md` D8's `normalize_channel_name` (trim + Unicode-aware `to_lowercase()`) is the kept behavior. `specs/channel-name-resolution/spec.md` was amended accordingly (its "Exact-String Derivation, No Normalization" requirement replaced with "Normalized Derivation — Trim + Lowercase"). Tasks 4.1–4.2 below implement normalization, not the old exact-string scenario.

## Review Workload Forecast

| Field                   | Value                                                                                                                                                                     |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Estimated changed lines | ~1100–1480 total across 4 slices (S1 ~350–450, S2 ~280–380, S3 ~220–300, S4 ~250–350)                                                                                     |
| 400-line budget risk    | High — proposal itself states the 400-line budget will be exceeded in one PR                                                                                              |
| Chained PRs recommended | Yes                                                                                                                                                                       |
| Suggested split         | PR 1 (S1) → PR 2 (S2) → PR 3 (S3) → PR 4 (S4), gates G1/G2 as checkpoints, not PRs                                                                                        |
| Delivery strategy       | ask-on-risk (default)                                                                                                                                                     |
| Chain strategy          | feature-branch-chain (user decision 2026-09-15) — PR 1 targets a tracker branch; PR 2-4 each target the immediately previous PR's branch; only the tracker merges to main |

Decision needed before apply: No (resolved)
Chained PRs recommended: Yes
Chain strategy: feature-branch-chain
400-line budget risk: High

### Suggested Work Units

| Unit | Goal                                                      | Likely PR    | Focused test command                                                                              | Runtime harness                                                                                                                | Rollback boundary                                                                                             |
| ---- | --------------------------------------------------------- | ------------ | ------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------- |
| 1    | S1 transport + session shell + UserId persistence fix     | PR 1         | `cargo test -p entropy-client voice::udp_client::` and `voice::session::` and `state::`           | N/A — pure Rust unit/integration tests, no audio hardware                                                                      | Revert `session.rs`, `state.rs` slots, `udp_client.rs`; restore `signaling/handler.rs`                        |
| 2    | S2 cpal capture/playback + mixer                          | PR 2         | `cargo test -p entropy-client voice::mixer::` (pure); capture/playback manual per #32 exception   | Manual mic+speaker smoke, one real Linux/macOS/Windows box each (D1/D3 validation)                                             | Revert `capture.rs`/`playback.rs` to `todo!()`; revert `mixer.rs` to `vec![]`                                 |
| 3    | S3 join path, JoinedChannel dispatch, bootstrap+keepalive | PR 3         | `cargo test -p entropy-client commands::channels::` and `commands::connection::`                  | Local two-process loopback against a running node (pre-G1 scripted manual)                                                     | Revert `channels.rs`/`connection.rs` join wiring; `join_voice_channel` returns `Err("not implemented")` again |
| 4    | S4 naming.rs + Svelte join-by-name UI                     | PR 4         | `cargo test -p entropy-client voice::naming::` ; Svelte component tests for `VoiceChannel.svelte` | N/A for naming (pure fn); manual click-through for UI trigger                                                                  | Revert `naming.rs`; revert Svelte files to mock-only rendering                                                |
| G1   | Manual gate: two devices, two homes, literal UUID         | after PR 1–3 | N/A                                                                                               | **Manual — two physical devices, two separate home NATs, non-localhost.** Not automatable, not skippable, not faked as passing | N/A — verification checkpoint, no code to roll back                                                           |
| G2   | Manual gate: same call, typed channel name                | after PR 4   | N/A                                                                                               | **Manual — same two-home setup, join by name through the UI.** Not automatable                                                 | N/A — verification checkpoint                                                                                 |

## Phase 1: S1 — Transport + Session Shell

- [x] 1.1 **[CRITICAL, do first]** In `src-tauri/src/commands/connection.rs:50`, persist the Hello `let user_id = UserId::new()` into `AppState` instead of dropping it (add `AppState.self_user_id` or equivalent). RED: unit test asserting the ID reachable from `AppState` after connect equals the one sent in Hello. GREEN: store it. [Req: VoiceSession Lifecycle Shell — self_id provenance, design Open Questions]
- [x] 1.2 RED→GREEN: `pack`/`unpack` round-trip test in `src-tauri/src/voice/udp_client.rs`; framing overhead asserted equal to `VoiceHeader::encoded_len()` (derived, never a literal 62). [Req: Encode-and-Send Pipeline — wire format scenario]
- [x] 1.3 RED→GREEN: `unpack` rejects truncated/malformed buffers without panicking (table test). [Req: Encode-and-Send Pipeline]
- [x] 1.4 RED→GREEN: silence packet round-trips with empty payload and `flags.is_silence() == true`. [Req: Join-Time Bootstrap Silence Packet — packet shape]
- [x] 1.5 Implement send/recv `select!` task skeletons in `udp_client.rs` per D6 (drain/keepalive/shutdown; recv/mix/shutdown); delete the stale `[4B peer_id][4B seq][encrypted opus]` doc comment.
- [x] 1.6 Create `src-tauri/src/voice/session.rs`: `VoiceSession` struct (D5) — socket, ring-split placeholders, thread/task handles, `start`/`stop` signatures; capture/playback still stubbed pending Phase 2.
- [x] 1.7 Modify `src-tauri/src/state.rs`: add `voice_session: Arc<tokio::sync::Mutex<Option<VoiceSession>>>` and `pending_join: Arc<Mutex<Option<oneshot::Sender<JoinedChannelMessage>>>>`; rename existing `ChannelId` alias to `ChannelIdStr` (compile-checked, client-internal only).
- [x] 1.8 Delete `src-tauri/src/voice/signaling/handler.rs` (dead divergent `ServerMessage` enum); remove `pub mod handler;` from `signaling/mod.rs`.
- [x] 1.9 Modify `src-tauri/src/voice/mod.rs`: declare `pub mod session;`.
- [x] 1.10 Add `ringbuf = "0.4"` to `src-tauri/Cargo.toml` (named fallback: `rtrb = "0.3"` if 0.4's `Split`/`Producer`/`Consumer` trait-import surface proves painful — no design change either way).

## Phase 2: S2 — Audio I/O (cpal)

- [x] 2.1 RED→GREEN: `mix_frames` pure table test in `src-tauri/src/voice/mixer.rs` — sum, positive clip, negative clip, empty input, single-frame identity. [Req: Receive-Decode-Mix-Playback Pipeline — both scenarios]
- [x] 2.2 Implement `src-tauri/src/voice/capture.rs`: cpal input stream on its own `std::thread` (D5, `!Send` never crosses `.await`), config via `device.supported_input_configs()` + `try_with_sample_rate(48_000)` (D3), mono-average downmix (not channel-0), `push_slice` into the SPSC ring, capacity 10 frames. **MUST use `Host::default_input_device()`; MUST NOT open a device by iterating `devices()` matching an `hw:X,Y` ALSA name** (D1).
- [ ] 2.3 Manual/smoke (per #32's Strict-TDD exception, not automatable): capture callback performs only a non-blocking `push_slice` and returns — code-path inspection confirming no lock, allocation, or blocking call inside the closure. [Req: RT-Safe Capture Callback — both scenarios] **NEEDS THE USER'S OWN HANDS-ON RUN on real hardware.** Code-path inspection by the implementer is done and documented (apply-progress), but that is not a substitute for the user's own verification on real hardware — left unchecked until the user runs it.
- [x] 2.4 Implement `src-tauri/src/voice/playback.rs`: cpal output stream on its own thread, config via `supported_output_configs()` + D3 negotiation, `pop_slice` from ring with `0.0` underrun fill (never a stale repeat), duplicate mono sample across output channel count. Same D1 `default_output_device()` constraint.
- [x] 2.5 Wire capture/playback threads and ring splits into `VoiceSession::start()`/`stop()` in `session.rs`; `tokio::time::interval(5ms)` drain on the Tokio side per D2, no waker anywhere in the RT path.
- [ ] 2.6 Manual/integration: stopping a running `VoiceSession` stops capture, playback, and both UDP directions with no orphaned thread/stream. [Req: VoiceSession Lifecycle Shell — stopping stops every sub-component] (manual mic+speaker smoke — real hardware, not mockable) **NEEDS THE USER'S OWN HANDS-ON RUN on real hardware with a physical mic/speaker.**
- [ ] 2.7 Manual, one real machine, before lock-in: PipeWire-default Linux desktop enumerates and opens `default` correctly, validating D1's ALSA-plugin-interception assumption. **NEEDS THE USER'S OWN HANDS-ON RUN on a real PipeWire-default Linux desktop.**

## Phase 3: S3 — Join Path + Bootstrap + Keepalive

- [x] 3.1 RED→GREEN: keepalive predicate pure fn test (`last_sent_at` precedes tick fires; recent send suppresses) in `session.rs`, injected `Instant`. [Req: NAT Keepalive During Silence — active mic traffic satisfies keepalive]
- [x] 3.2 Implement D4 bootstrap send: on `VoiceSession::start()` completion, send one header-only empty-payload `is_silence()` packet immediately, before capture produces a frame. Automated real-UDP-socket test asserting the FIRST packet sent is the silence packet (predates the `select!` loop, so structurally precedes any mic-derived frame in this slice's wiring). [Req: Join-Time Bootstrap Silence Packet — bootstrap precedes mic audio]
- [x] 3.3 Implement the keepalive branch in the send task's `select!` (injected interval, 18s in production — inside the 15–25s window), gated on 3.1's predicate. Automated real-UDP-socket test with a short injected interval: at least one packet within the configured silence window. [Req: NAT Keepalive During Silence — fires within window]
- [x] 3.4 Modify `src-tauri/src/commands/connection.rs`: add `app: tauri::AppHandle<R>` param (generic over `Runtime`, testable via `tauri::test::mock_app()`) to `connect_to_node`; clone `pending_join` + `voice_session` into the existing spawned recv loop (no second reader task).
- [x] 3.5 RED→GREEN: extend the loop's `Ok(msg)` arm to `match` `ServerMessage::JoinedChannel(m)` — take pending sender, `send(m)`, emit `voice://joined`; other variants keep today's `debug!`. Static/code-structure test confirming exactly one QUIC reader/dispatch loop exists, plus a real local-QUIC integration test. [Req: JoinedChannel Dispatch In The Existing Recv Loop — both scenarios]
- [x] 3.6 Integration test: receiving `JoinedChannel{existing_participants,..}` seeds the mixer's known-sender set (`VoiceSession.known_senders`) and activates the pipeline (`VoiceSession::start()`). [Req: JoinedChannel Dispatch — activates pipeline]
- [x] 3.7 RED→GREEN: implement real `join_voice_channel` in `src-tauri/src/commands/channels.rs` — install `pending_join` sender, write `ClientMessage::JoinChannel`, await under `tokio::time::timeout(5s)`, real error on timeout (not hang), no `Err("not implemented")`. [Req: Real Join Command — both scenarios] (real local-QUIC integration test against a `FakeNode` test harness). Channel-name disambiguation (D8, literal-UUID vs. typed-name) is Phase 4/`naming.rs` scope — this slice resolves `channel_id` via `.parse()` (literal UUID / G1 path) only.
- [x] 3.8 Integration test: after a successful join, `state.rs`'s `voice_session` slot holds exactly one `VoiceSession` scoped to that channel; mutex held only for the non-awaiting store (D5 ordering). [Req: VoiceSession Lifecycle Shell — state holds exactly one session per join]

## Phase 4: S4 — Naming + UI

- [x] 4.1 RED→GREEN: `channel_id_from_name` determinism test in new `src-tauri/src/voice/naming.rs` — same name twice ⇒ equal `ChannelId`; distinct names ⇒ distinct `ChannelId`; no I/O, no network access attempted. [Req: Deterministic Client-Side UUID v5 Derivation, Pure Function No I/O]
- [x] 4.2 RED→GREEN: normalization scenario tests via `normalize_channel_name` (trim + Unicode-aware lowercase) — `"Lobby"` and `"lobby "` derive the SAME `ChannelId`; `"  Competitivo "` and `"competitivo"` derive the SAME `ChannelId` (design.md D8's golden example); `"voice chat"` and `"voicechat"` derive DIFFERENT `ChannelId`s (internal whitespace is never collapsed, only leading/trailing trim + lowercase apply). [Req: Normalized Derivation — Trim + Lowercase]
- [x] 4.3 RED→GREEN: golden literal test pinning the derived namespace UUID (`Uuid::new_v5(&Uuid::NAMESPACE_DNS, b"voice.entropy.chat")`) so a future label edit is a visible test failure.
- [x] 4.4 Add `uuid` feature `v5` to `src-tauri/Cargo.toml`.
- [x] 4.5 Wire disambiguation into `join_voice_channel` (`channels.rs`): `channel_id.parse()` first (literal-UUID path, G1), fall back to `voice::naming::channel_id_from_name` (typed-name path, G2). Unit test on the command boundary confirming the String↔ChannelId conversion happens inside `join_voice_channel`, not the frontend. [Req: Real Join Command — String-to-ChannelId conversion internal]
- [x] 4.6 Modify `src-tauri/src/voice/mod.rs`: declare `pub mod naming;`.
- [x] 4.7 RED→GREEN (component test): add a typed-channel-name join trigger to `src/features/channels/VoiceChannel.svelte` and/or `ChannelSidebar.svelte`, calling `invoke('join_voice_channel', { channelName })`, replacing the current no-op click state; listen for `voice://joined`. [Req: UI Join Trigger — both scenarios]
- [x] 4.8 Update `src/data/mock.js` as needed so join-by-name UI does not depend on removed mock-only rendering paths.

## Phase 5: Validation Gates (manual, non-automatable — do not fake as passing)

- [ ] 5.1 **G1** — Two real devices, two separate home networks (non-localhost), join by literal UUID: audible both directions. Assert the join-time silence packet (3.2) leaves before any mic audio via tcpdump/`trace!`. Run after PR 1–3 (S1–S3) land.
- [ ] 5.2 **G2** — Same two-home setup, join by typed channel name through the UI (4.7). Run after PR 4 (S4) lands.
- [ ] 5.3 Record the fast-follow robustness scope (jitter buffer, idle-timeout GC, PLC wiring, `catch_unwind` decode, device-error recovery) as a named follow-up change — do not fold into this change's scope.
