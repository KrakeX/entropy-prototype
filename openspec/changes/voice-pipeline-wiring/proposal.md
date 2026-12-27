---
name: sdd/voice-pipeline-wiring/proposal
project: entropy-desktop-app
---

# Proposal: Voice Pipeline Wiring — First Live Two-Device Call

## Intent

Every audio path in the client is a stub: `capture.rs`, `playback.rs`, `udp_client.rs` are `todo!()`, `mixer.rs` returns `vec![]`, `join_voice_channel` returns `Err("not implemented")`, and clicking a voice channel has no handler. The server side is ready (SFU auto-creates channels on join, relays blindly, binds `0.0.0.0`), and `codec.rs` is done and green (#473/#477). Acceptance goal #501 — two physical home devices, not localhost, joining the same **named** channel and holding a live two-way conversation — is blocked only by client wiring plus one missing concept: the protocol has no channel name, only opaque UUIDs.

## Scope

Structured as slice boundaries so `sdd-tasks` can chain PRs (the 400-line budget will be exceeded in one PR).

### In Scope

- **S1 — transport + session shell**: `udp_client.rs` framing to the frozen wire contract (`[header_len u32 BE][bincode(VoiceHeader)][bare Opus]`, 62 B overhead, payload ≤ 1338), new `voice/session.rs`, `state.rs` `voice_session` slot, `String`↔`ChannelId` boundary resolved **inside** `join_voice_channel`, deletion of the dead `signaling/handler.rs`.
- **S2 — audio I/O**: cpal 0.18.2 capture/playback with explicit sample-rate negotiation via `supported_*_configs()`, lock-free non-blocking handoff out of the RT callback, naive `mixer.rs` summation.
- **S3 — join path**: real `join_voice_channel`, `ServerMessage::JoinedChannel` dispatched inside the existing `connection.rs:101-117` loop (extended in place, no second reader), immediate join-time silence packet, ~15–25 s keepalive during silence.
- **S4 — naming + UI**: pure `channel_name → Uuid::new_v5(FIXED_NAMESPACE, name) → ChannelId` function; join-by-typed-name trigger in `VoiceChannel.svelte` / `ChannelSidebar.svelte`.
- **Gate G1** (after S1–S3, literal-UUID join): two real devices, two homes, audible both ways.
- **Gate G2** (after S4): same, joining by typed name.

### Out of Scope

- **Named fast-follow, not dropped**: jitter buffer, idle-timeout GC, PLC wiring into the pipeline, `catch_unwind` decode, device-error recovery — the rest of #32/#473's robustness envelope.
- Auth / session security (#28). Server-side channel-name registry (deferred follow-up). Channel discovery/listing UI — the server has no listing capability, hence join-by-typed-name. Reconnection resilience, multi-channel polish.

## Capabilities

### New Capabilities

- `channel-name-resolution`: deterministic client-side UUID v5 derivation from a typed channel name; no server or protocol change.
- `voice-session-pipeline`: capture→encode→UDP send and UDP recv→decode→mix→playback under a `VoiceSession` lifecycle, MVP robustness only.
- `voice-channel-join`: join command, `JoinedChannel` dispatch, join-time bootstrap packet, NAT keepalive, UI trigger.

### Modified Capabilities

- None. `openspec/specs/` does not exist in this repo yet.

## Approach

Target architecture is **not reopened** — design #32 plus the #473 f32/`opus_rs` amendment stand. This change decides _sequencing_: build the thinnest pipeline that can carry a real call, on #32's socket and thread topology, and prove it against real consumer NATs early (G1) rather than after the full robustness layer. Naming takes the zero-cross-repo path: both clients derive the same UUID from the same string, so `ChannelManager::join()`'s auto-create puts them in one channel with no server work.

Two constraints are load-bearing, not stylistic. `voice_router.rs` silently excludes any peer with `udp_addr = None` (test `get_forward_targets_skips_none_addr_target`), so the join-time silence packet is required for audio to flow at all. And the cpal callback runs on a native RT thread — no lock, block, or allocation inside it.

## Affected Areas

| Area                                                 | Impact    | Description                                              |
| ---------------------------------------------------- | --------- | -------------------------------------------------------- |
| `src-tauri/src/voice/udp_client.rs`                  | Modified  | Real send/recv; delete the stale wire-format doc comment |
| `src-tauri/src/voice/capture.rs`, `playback.rs`      | Modified  | cpal streams, negotiated config, lock-free handoff       |
| `src-tauri/src/voice/mixer.rs`                       | Modified  | Per-sender decode + summation with clipping              |
| `src-tauri/src/voice/session.rs`                     | New       | `VoiceSession` lifecycle, keepalive, teardown            |
| `src-tauri/src/commands/channels.rs`                 | Modified  | Real `join_voice_channel`                                |
| `src-tauri/src/commands/connection.rs`               | Modified  | Extend existing recv loop in place                       |
| `src-tauri/src/state.rs`                             | Modified  | `voice_session` slot; `ChannelId` alias reconciliation   |
| `src-tauri/src/signaling/handler.rs`                 | Removed   | Dead divergent `ServerMessage` enum                      |
| `src/features/channels/*.svelte`, `src/data/mock.js` | Modified  | Join-by-name trigger over mock rendering                 |
| `src-tauri/src/voice/codec.rs`                       | Untouched | Given dependency (#473)                                  |

## Risks

| Risk                                                                                | Likelihood | Mitigation                                                                                                                                                                               |
| ----------------------------------------------------------------------------------- | ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Cross-home-NAT UDP reachability empirically unverified (CGNAT, router firmware)     | Med        | **Gate G1 runs early, before the fast-follow investment.** Topology is client→fixed server address, which RFC 4787 tolerates under cone _and_ symmetric NAT; keepalive holds the mapping |
| cpal hard-fails on sample-rate mismatch (confirmed Windows, unverified macOS/Linux) | Med        | Negotiate via `supported_*_configs()` up front; resampling is the named exit if 48 kHz is unavailable                                                                                    |
| Linux ALSA vs PulseAudio/PipeWire cargo feature unresolved                          | Med        | **Open decision for `sdd-design`** — must not default silently; validate on a real PipeWire desktop                                                                                      |
| Stripped pipeline glitches under jitter or peer departure                           | High       | Accepted for MVP; the fast-follow slice is scoped, not optional                                                                                                                          |
| Missing join-time silence packet → one-way or dead audio, no error                  | Med        | Explicit S3 deliverable and a G1 assertion                                                                                                                                               |
| Wrong `ServerMessage` enum wired from dead `handler.rs`                             | Low        | Deleted in S1                                                                                                                                                                            |

## Rollback Plan

Purely additive and revertible per slice; no migration, no persisted state, no protocol or server change to undo. Reverting S4 restores mock-only rendering; reverting S1–S3 returns the stubs and leaves `voice_session` as `None`, so the working QUIC connect/Hello path is unaffected. `codec.rs` and the sibling `entropy-protocol` crate are never touched.

## Dependencies

- `codec.rs` / `opus_rs =0.1.33` (#473/#477) — done.
- Frozen wire contract in `entropy-protocol` — verified on disk, unchanged.
- A reachable running `entropy-server-nodes` shard (UDP 7700, QUIC 7701) on a non-localhost address for G1/G2.
- cpal 0.18.2.

## Success Criteria

- [ ] `join_voice_channel` joins a real channel and returns without `not implemented`.
- [ ] Two clients typing the same channel name derive an identical `ChannelId` (unit-tested pure function).
- [ ] A silence packet leaves each client immediately on join, before any mic audio.
- [ ] Keepalive transmits within 15–25 s during continuous silence.
- [ ] **G1**: two devices in two homes hear each other, both directions, joining by literal UUID.
- [ ] **G2**: the same call works joining by typed channel name from the UI.
- [ ] Nothing blocks, locks, or allocates inside the cpal callback.
- [ ] Fast-follow robustness scope recorded as a named follow-up change.
