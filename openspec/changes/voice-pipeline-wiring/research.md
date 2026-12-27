---
name: sdd/voice-pipeline-wiring/research
project: entropy-desktop-app
---

# SDD Research Envelope — voice-pipeline-wiring (status: collected)

## Executive summary

cpal 0.18.2 (current stable) gives `Host→Device→Stream` API with f32 sample format directly available (matches codec layer). Stream is Send+Sync on all platforms since 0.17+ (only historical exception was Android). Callbacks run on native RT audio threads (CoreAudio/WASAPI/ALSA) — must not block/lock/allocate inside them; hand off via lock-free ring/bounded channel. cpal does NOT auto-resample — mismatched sample rate can hard-fail (`StreamConfigNotSupported`, confirmed on Windows/WASAPI via GitHub issue, not independently verified on macOS/Linux). NAT reachability for this exact topology (client sends first, fixed known server address, server replies to observed source) is materially more reliable than general P2P hole punching — works under cone AND symmetric NAT, because the destination address never varies (unlike STUN-based P2P where peer address differs from the address used to learn the mapping).

## Key claims

### Lane 1 — cpal

- C1: cpal 0.18.2 current stable (docs.rs, 2026-08-16).
- C2-C4: `default_host()→default_input/output_device()→Stream`; `build_input/output_stream(config, data_cb, err_cb, timeout)`; `SampleFormat::F32` first-class (docs.rs).
- C5: `Stream: Send + Sync` on all platforms since cpal 0.17+ (GitHub RustAudio/cpal#818) — can be held in Tauri-managed state, moved across threads.
- C6/C7: cpal docs don't state RT-safety rules explicitly, but callback runs on native RT audio thread by inheritance — never block/lock/allocate in the callback (general RT-audio rule, Ross Bencina reference). Use lock-free SPSC ring or non-blocking `try_send` from the callback; heavy work (encode, UDP send) on a separate consumer thread.
- C8: cpal does NOT auto-resample; `build_output_stream` can fail with `StreamConfigNotSupported` on rate mismatch (confirmed Windows/WASAPI via cpal GitHub issue #593; NOT independently verified on macOS CoreAudio/Linux ALSA — CoreAudio is known in the broader ecosystem to sometimes silently resample, unconfirmed here). App must enumerate `supported_*_configs()` and either pick a 48kHz-capable config or resample manually (candidate crates surfaced but not vetted: `fixed-resample`, `rubato`).
- C9 (moderate confidence, unverified against cpal's own README/Cargo.toml): Linux default backend is raw ALSA; PulseAudio/PipeWire/JACK support needs an explicit cargo feature — cpal doesn't auto-detect a running desktop sound server.

### Lane 2 — NAT/UDP

- C10: Client-initiated-first, fixed-server-address topology is NOT general P2P hole punching — it's ordinary client/server UDP traversal (same as any UDP game server / SFU). Works under cone AND symmetric/address-dependent NAT per RFC 4787, because destination is always the same server IP:port (symmetric NAT only breaks P2P where the peer's real address differs from a STUN-learned address).
- C11: RFC 4787 MUST ≥2min UDP mapping timeout, RECOMMENDS ≥5min default.
- C12: RFC 7675 (ICE consent freshness) ~15s keepalive / 30s dead-pair timeout is the de facto VoIP-industry-safe interval, comfortably under the RFC 4787 floor.

## Gaps (explicitly unresolved, flag to propose/design)

- cpal Linux PulseAudio/PipeWire feature-flag exact names unverified against source.
- Sample-rate-mismatch failure mode NOT independently verified on macOS/Linux (only Windows confirmed).
- Real per-vendor consumer-router NAT timeout data doesn't exist generically — varies by router/firmware, genuinely needs empirical testing on target hardware, not resolvable by research.
- How common symmetric NAT actually is on residential routers is qualitative consensus only, not measured — though per C10 this doesn't materially matter for this topology.
- Tauri 2 + cpal macOS mic-after-signing issue (tauri-apps/tauri#9928) found but is an entitlements/signing concern already owned by client-codec-packaging, not this lane.

## Risks

- If C9 confirmed, shipping without pulseaudio/pipewire feature could cause device-enumeration mismatches on modern PipeWire-default Linux distros — needs explicit decision.
- If sample-rate hard-fail applies cross-platform (not just Windows), design must budget a resampling step or defensive config negotiation upfront, not reactively.
- Symmetric-NAT risk likely a non-issue per C10 but should still be empirically validated against ≥1 real consumer router before treating as fully closed.

## next_recommended

Proceed to sdd-propose with: (a) cpal 0.18.2 pinned, lock-free ring buffer from audio callback to encode/UDP worker thread; (b) explicit sample-rate negotiation via supported_*_configs() with resample fallback; (c) client-side keepalive ~15-25s during silence to hold NAT mapping open; (d) explicit Linux ALSA-only vs PulseAudio/PipeWire feature decision, validated against a real PipeWire desktop before lock-in.

## Sources

S1 docs.rs/crate/cpal/latest | S2 docs.rs/cpal/latest/cpal | S3 github.com/RustAudio/cpal/issues/593 | S4 github.com/RustAudio/cpal/issues/818 | S5 docs.rs/cpal/latest/src/cpal/traits.rs.html | S6 rossbencina.com/code/real-time-audio-programming-101-time-waits-for-nothing | S7 RFC 4787 (datatracker.ietf.org/doc/html/rfc4787) | S8 RFC 7675 (datatracker.ietf.org/doc/html/rfc7675)
