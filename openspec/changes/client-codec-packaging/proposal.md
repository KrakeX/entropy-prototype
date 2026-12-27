# Proposal: Client Opus Codec Dependency + macOS Microphone Entitlements

## Intent

Two blockers stop client voice. (1) No Opus dependency is active — `src-tauri/Cargo.toml:28` holds `# audiopus = "0.2"`, so `voice/codec.rs` cannot compile. (2) `tauri.conf.json` has no `bundle.macOS` block and the repo has no `Entitlements.plist`, so under hardened runtime macOS TCC denies the microphone **silently** — no prompt, no error, captured silence. `NSMicrophoneUsageDescription` alone is insufficient; `com.apple.security.device.audio-input` must be in the code signature (Apple docs; `tauri-apps/tauri#9928`). A defect today, not a future risk.

## Scope

### In Scope

- Add `opus_rs` (restsend, pure Rust, BSD-3-Clause) to `src-tauri/Cargo.toml`.
- Prove the crate at fixed params: 48 kHz, 20 ms, mono, 64 kbps, `Application::Voip`; encode/decode round-trip; encoded frame ≤ `MAX_VOICE_PAYLOAD_SIZE` (1338).
- Create `src-tauri/Entitlements.plist` with `com.apple.security.device.audio-input`, plus WebView `allow-jit` and `allow-unsigned-executable-memory`.
- Add `bundle.macOS` (`entitlements`, `minimumSystemVersion`) and `NSMicrophoneUsageDescription`.
- Record the packet-loss position below as a binding contract.

### Out of Scope

- CI matrix, code signing, notarization, Windows signing (deferred; Apple Developer Program will be obtained separately).
- The voice pipeline itself (capture/mixer/playback/UDP) — owned by design #32.
- Upstream FEC contribution; latency spike; `bundle.icon`.

## Capabilities

### New Capabilities

- `opus-codec-binding`: pure-Rust Opus encode/decode dependency, fixed params, and packet-loss behavior contract.
- `macos-microphone-entitlements`: entitlements, Info.plist keys, and bundle config required for mic capture.

### Modified Capabilities

- None. `openspec/specs/` does not exist in this repo yet.

## Approach

`opus_rs` is pure Rust: no C toolchain, nothing to static-link, zero end-user runtime dependency. Entitlements are configured now regardless of signing status — correctness does not wait for a certificate.

**Packet-loss position (binding, reconfirmed 2026-09-15 after D0, engram #483).** `opus_rs`'s encoder can request FEC (`use_inband_fec`, `packet_loss_perc`), but the public decoder API never requests it — `decode_fec` does not exist and the SILK LBRR decode path is unreachable from outside the crate. Combined with lossy UDP to a blind-relay SFU that never decodes, no layer recovers a lost packet. The client ships **PLC-only concealment with accepted, instrumented degradation** — a decision now made with concealment's invocability _confirmed_, not assumed: D0 proved a TOC-only packet drives real SILK/CELT concealment via `FLAG_PACKET_LOST`.

| Option                              | Verdict                                                                                                                                                                                                                                                                       |
| ----------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Accept + document + instrument loss | **Chosen.** Makes degradation measurable instead of anecdotal.                                                                                                                                                                                                                |
| Compensate via jitter-buffer depth  | **Rejected as a category error.** Depth absorbs jitter/reorder; it cannot reconstruct a packet that never arrived. Design #32's 40 ms pre-roll stays a reorder measure.                                                                                                       |
| Upstream FEC contribution           | **Deferred**; the named exit if measured loss makes MVP quality unacceptable. D0 found the decoder-side gap is a wiring/plumbing issue (the LBRR path exists internally but isn't exposed), a smaller contribution than originally assumed — still out of scope for this MVP. |

Accepted consequence: concealment is now confirmed _invocable_ (D0), but its _quality_ under loss is still unverified — issue #24 documents `opus_rs` PLC diverging from the C reference and no commit refutes it. Loss rate and concealed-frame count must be counted and surfaced.

## Affected Areas

| Area                           | Impact   | Description                                                           |
| ------------------------------ | -------- | --------------------------------------------------------------------- |
| `src-tauri/Cargo.toml`         | Modified | Replace commented `audiopus` with `opus_rs`                           |
| `src-tauri/Entitlements.plist` | New      | Audio-input + WebView entitlements                                    |
| `src-tauri/tauri.conf.json`    | Modified | `bundle.macOS.entitlements`, `minimumSystemVersion`, mic usage string |
| `src-tauri/src/voice/codec.rs` | Modified | Round-trip proof only — not pipeline implementation                   |

## Risks

| Risk                                                                                                     | Likelihood | Mitigation                                                                                                                       |
| -------------------------------------------------------------------------------------------------------- | ---------- | -------------------------------------------------------------------------------------------------------------------------------- |
| No usable FEC (decoder can't consume it) → unrecoverable loss                                            | High       | Accepted tradeoff above; instrument loss; upstream FEC wiring is the named exit, now known to be smaller in scope than assumed   |
| No per-20 ms-frame latency figure (p50/p99/p999); only an aggregate Criterion 500 ms/20-sample benchmark | Med        | **Open.** Close with an in-repo `cargo bench` timing single `encode()`/`decode()` calls on target hardware, under synthetic loss |
| Pre-1.0 (0.1.33, ~6.5 months); RFC 6716 conformance claimed, not demonstrated                            | Med        | Pin exact version; round-trip test; `unsafe-libopus` is the fallback                                                             |
| Entitlements untestable until a signed build exists                                                      | Med        | Manual QA on the first signed build is a release gate                                                                            |

## Rollback Plan

Revert the `Cargo.toml` dependency line and `tauri.conf.json`'s `bundle.macOS` block, and delete `Entitlements.plist`. No migrations, no persistent state. Revert codec and entitlements independently — reverting the entitlement reintroduces the silent-mic defect.

## Dependencies

- Frozen wire contract: `[header_len u32 BE][bincode(VoiceHeader)][bare Opus]`, 62-byte overhead, `MAX_VOICE_PACKET_SIZE` 1400, `MAX_VOICE_PAYLOAD_SIZE` 1338.
- Design #32 owns the pipeline consuming this codec.

## Success Criteria

- [ ] `cargo build` succeeds with `opus_rs`; no C toolchain required.
- [ ] Round-trip test passes at 48 kHz / 20 ms / mono / 64 kbps; encoded frame ≤ 1338 bytes.
- [ ] `Entitlements.plist` exists and `tauri.conf.json` references it via `bundle.macOS.entitlements`.
- [ ] `NSMicrophoneUsageDescription` present in the built bundle's Info.plist.
- [ ] Packet-loss position documented in the codec spec, including the no-FEC consequence.
