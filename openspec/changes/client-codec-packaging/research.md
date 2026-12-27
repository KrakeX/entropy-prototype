# SDD Research Evidence — client-codec-packaging

```yaml
schema: gentle-ai.sdd-research/v1
revision: 3
outcome: done
```

> **Revision 2 — orchestrator correction.** Revision 1 asserted that `restsend/opus-rs` issue #24 was OPEN and "currently-unaddressed". The orchestrator verified this directly and it is WRONG: issue #24 is **CLOSED**. The correction and what independent verification did and did not establish are recorded in `orchestrator_verification` below and folded into claim C6. All other revision-1 content stands as written.
>
> **Revision 3 — orchestrator correction (2026-09-15, engram #483).** Claim C6's "no FEC API" framing is imprecise. D0 read the vendored crate source directly (not docs.rs, which is only 1.68% documented) and found the encoder-side FEC controls exist and are wired; the actual gap is that the decoder cannot consume them. The correction is folded into claim C6 and the `product_choices` section below. It does not change the two-way candidate choice or the PLC-quality risk (issue #24's divergence-from-C-reference claim is untouched) — only the shape of the FEC gap.

## admission

Tool access used: `WebSearch`, `WebFetch` only (open-web + documentation grants). No repository or Engram state was read or mutated by the research actor. `codegraph_explore` was not applicable (no repo-structural question). Two access limitations encountered: `crates.io` HTML pages are JS-rendered and returned empty via `WebFetch` (worked around via the `crates.io` public JSON API, class `crates-registry`); `developer.apple.com`'s entitlement page is also JS-rendered (worked around via a `WebSearch` snippet quoting the page verbatim — flagged with lower confidence than a direct fetch).

## orchestrator_verification

Performed by the orchestrator after the research actor returned, on 2026-09-15, to check the single most decision-changing claim before persistence.

| Checked                            | Method                                               | Result                                                                                                                                                                                                                                                                                                                                                                           |
| ---------------------------------- | ---------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `restsend/opus-rs` issue #24 state | direct fetch of the issue                            | **CLOSED**, not open. Filed 2026-09-05 by `Rumia-Channel`. Revision 1 was wrong on this point.                                                                                                                                                                                                                                                                                   |
| Issue #24 technical content        | direct fetch                                         | Stands verbatim: "Lost-frame PLC uses packet TOC, unchunked, CELT empty-decodes; **no FEC API**; extensions ignored." C reference "caps PLC at last frame_size, splits over-20ms, clamps sub-20ms, runs CELT PLC in prev mode."                                                                                                                                                  |
| Was the gap fixed before closing?  | fetch of `restsend/opus-rs` commit history on `main` | **Not established.** The most recent commit (2026-09-07) reads: "fix: multi-frame SILK decode, stereo headers, PLC/resampler **panics**; harden panic surfaces (issues #15, #27); bump 0.1.33". It hardens PLC _panic surfaces_ and cites issues #15 and #27 — **not** #24. **No commit in the visible history mentions FEC, forward error correction, or `decode_fec` at all.** |
| `unsafe-libopus` registry metadata | crates.io JSON API                                   | Confirmed: `newest_version` 0.1.3, `max_version` 0.2.0, created 2023-02-13, **updated 2024-11-21**, BSD-3-Clause, "libopus transpiled to rust by c2rust".                                                                                                                                                                                                                        |

**Net effect:** closing the issue did not, on the available evidence, close the FEC gap. Hardening a panic is not the same as implementing correct PLC semantics under loss. The FEC absence remains unrefuted.

## questions

- **R1** Identify every credible pure-Rust Opus implementation usable from a Tauri 2 Rust backend.
- **R2** Does each candidate pass the official Opus test vectors / RFC 6716 conformance suite? Distinguish claim from demonstration.
- **R3** What per-frame (20 ms, 48 kHz, mono) encode/decode latency evidence exists, and by what methodology?
- **R4** Does each implement PLC, in-band FEC, DTX, bitrate/bandwidth control, `OPUS_APPLICATION_VOIP`, decoder-side `decode_fec`?
- **R5** Exact license of each candidate and of any code it derives from.
- **R6** Exact macOS requirements to capture microphone audio in a signed + notarized app, and how Tauri 2 emits them.
- **R7** (a) Does the Tauri 2 Windows MSVC build bundle the MSVC CRT? (b) Does an empty `bundle.icon: []` break `tauri build`?

## answers

### R1 — Candidate identification

Viable: `unsafe-libopus` (DCNick3) and `opus_rs` / opus-rs (restsend). Discounted: `oxideav-opus` (OxideAV) — currently a non-functional scaffold, see C7. Located but not deep-verified: `ruopus` (jmg049), `opus-decoder` (decoder-only), `opuscule` (decoder-only), `ropus` (fixed-point port), and `opus-codec` (Deniskore — this is **FFI bindings**, not pure Rust, despite the name).

### R2 — Correctness / conformance

`unsafe-libopus` **demonstrates** conformance: it reuses most of libopus's own C test suite (IETF test vectors) and compares bit-for-bit against libopus 1.3.1 output for both encoder and decoder. This is an in-repo, self-run demonstration — but pinned to the 1.3.1 reference, not current libopus.

`opus_rs` **claims** RFC 6716 conformance and self-labels "Production-ready", but no IETF-vector or CI-conformance evidence was found accompanying that label, and issue #24 documents real decoder behavioral gaps versus the C reference.

`oxideav-opus`'s bit-exact/SNR conformance claims apply to a **retired** implementation, not the published crate (C7).

### R3 — Realtime latency evidence

**No rigorous per-20ms-frame number exists for any candidate.** Both anticipated traps are confirmed real:

- `opus_rs`: Criterion benchmark (`opus_vs_c_bench`) — 20 samples, 100 ms warm-up, 500 ms measurement window, real speech input, versus libopus 1.6.1 on x86-64 AVX2/FMA and Apple Silicon. This is a **throughput/aggregate** measurement, not per-frame worst-case, jitter, or tail latency.
- `unsafe-libopus`: "~20% slower than the C version on my machine" — no benchmark tool, sample size, hardware spec, or frame size stated.

### R4 — Feature completeness for lossy UDP voice

`opus_rs`: `Application::Voip` supported. PLC/FEC are **demonstrated deficient** per issue #24 — the wrapper decoder "follows a stale TOC and CELT-decodes 0-bit payloads" instead of the C behavior, and exposes **no FEC API**. See `orchestrator_verification`: the issue is closed, but no commit evidences an FEC fix.

`unsafe-libopus`: no PLC/FEC/DTX statement found in its documentation either way. Structurally the transpile covers the full `celt/` and `silk/` trees, which upstream contain PLC/FEC/DTX logic, making silent omission unlikely — but this is an **inference from source-tree structure**, not a demonstration. Recorded in `uncertainty`, not `claims`.

### R5 — Licensing

`unsafe-libopus`: BSD-3-Clause, matching libopus exactly (direct transpile). `opus_rs`: BSD-3-Clause per its own `COPYING`, consistent with being a port of BSD-3-Clause libopus 1.6. `oxideav-opus`: MIT, but its own registry description says the prior implementation was "retired under the workspace clean-room policy" — a licensing red flag for the retired code that its README benchmarks describe.

### R6 — macOS microphone under hardened runtime

Confirmed by two independent sources. Apple's entitlement documentation states `com.apple.security.device.audio-input` "indicates whether the app may record audio using the built-in microphone and access audio input using Core Audio", and it must be present **in the code signature** in addition to `NSMicrophoneUsageDescription` in Info.plist. Without it, TCC denies silently with no prompt. `tauri-apps/tauri#9928` independently reproduces exactly this with `cpal` on a signed Tauri app: works unsigned, fails silently once signed. Tauri 2 wires it via `tauri.conf.json > bundle > macOS > entitlements` referencing an `Entitlements.plist`; the WebView additionally requires `com.apple.security.cs.allow-jit` and `com.apple.security.cs.allow-unsigned-executable-memory`.

### R7 — Smaller unknowns

(a) No authoritative statement found that Tauri/Rust statically links or auto-bundles the MSVC CRT. Tauri's Windows Installer docs frame VC++ Redistributables as an optional developer-configured NSIS post-install hook, implying no automatic bundling. Moderate confidence, not certainty.

(b) Confirmed for the **Linux AppImage** bundler specifically: an empty `bundle.icon` array panics `tauri-bundler` with "couldn't find a square icon to use as AppImage icon". **Not** confirmed for macOS or Windows targets.

## sources

| id  | class                         | title                                                                      | publisher                 | url                                                                                                          | accessed_at |
| --- | ----------------------------- | -------------------------------------------------------------------------- | ------------------------- | ------------------------------------------------------------------------------------------------------------ | ----------- |
| S1  | source-repo                   | DCNick3/unsafe-libopus: libopus transpiled to rust by c2rust               | GitHub                    | https://github.com/DCNick3/unsafe-libopus                                                                    | 2026-09-15  |
| S2  | source-repo                   | restsend/opus-rs: A pure-Rust implementation of the Opus audio codec       | GitHub                    | https://github.com/restsend/opus-rs                                                                          | 2026-09-15  |
| S3  | issue-tracker                 | Wrapper decoder gaps: loss PLC, transition bridges, extensions (Issue #24) | GitHub (restsend/opus-rs) | https://github.com/restsend/opus-rs/issues/24                                                                | 2026-09-15  |
| S4  | crates-registry               | oxideav-opus — crates.io API                                               | crates.io                 | https://crates.io/api/v1/crates/oxideav-opus                                                                 | 2026-09-15  |
| S5  | issue-tracker                 | [bug] Access the microphone from Rust on macos (Issue #9928)               | GitHub (tauri-apps/tauri) | https://github.com/tauri-apps/tauri/issues/9928                                                              | 2026-09-15  |
| S6  | official-docs                 | Audio Input Entitlement                                                    | Apple Inc.                | https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.device.audio-input | 2026-09-15  |
| S7  | official-docs                 | macOS Application Bundle / Code Signing, Tauri v2                          | Tauri                     | https://v2.tauri.app/distribute/macos-application-bundle/                                                    | 2026-09-15  |
| S8  | official-docs + issue-tracker | Windows Installer (Tauri v2) and tauri-action Issue #1049                  | Tauri / GitHub            | https://v2.tauri.app/distribute/windows-installer/ ; https://github.com/tauri-apps/tauri-action/issues/1049  | 2026-09-15  |
| S9  | source-repo                   | restsend/opus-rs commit history on main                                    | GitHub                    | https://github.com/restsend/opus-rs/commits/main                                                             | 2026-09-15  |
| S10 | crates-registry               | unsafe-libopus — crates.io API                                             | crates.io                 | https://crates.io/api/v1/crates/unsafe-libopus                                                               | 2026-09-15  |

**Excerpts**

- **S1** — "The decoder is tested by decoding the test vectors and comparing the results with the C implementation... The C version [with intrinsics] is about 20% faster than the rust version on my machine. Licensed under BSD 3-clause."
- **S2** — "A pure-Rust implementation of the Opus audio codec (RFC 6716), ported from the reference C implementation (libopus 1.6)... Production-ready. `cargo bench --opus_vs_c_bench`: 20 samples, 100ms warm-up, 500ms measurement window vs libopus 1.6.1. Application::Voip supported. See COPYING (BSD-3-Clause)."
- **S3** — "C caps PLC at last frame_size, splits over-20ms, clamps sub-20ms, runs CELT PLC in prev mode [versus Rust] follows a stale TOC... no FEC API... Unimplemented extension types: QEXT, DRED, decode_gain, soft-clip." Filed 2026-09-05 by `Rumia-Channel`. **State: CLOSED** (orchestrator-verified).
- **S4** — "description: 'Opus audio codec — orphan-rebuild scaffold pending clean-room re-implementation.' license: MIT, max_version 0.0.14, created 2026-04-19, updated 2026-09-01."
- **S5** — "Recording via cpal works in dev/unsigned builds; once the app is signed, the permission popup does not appear and the microphone does not record, despite NSMicrophoneUsageDescription being present in Info.plist."
- **S6** — "A Boolean value that indicates whether the app may record audio using the built-in microphone and access audio input using Core Audio." (retrieved via search-index snippet; direct fetch returned only the page title due to client-side rendering)
- **S7** — "Reference the entitlements file in `tauri.conf.json > bundle > macOS > entitlements`... create an `Entitlements.plist` in `src-tauri`..."
- **S8** — "You can use installer hooks to automatically install system dependencies... like Visual C++ Redistributables" / "tauri-bundler searches the bundle.icon list for a square PNG when building the AppImage; an empty array caused the 'couldn't find a square icon to use as AppImage icon' panic."
- **S9** — Most recent commit 2026-09-07: "fix: multi-frame SILK decode, stereo headers, PLC/resampler panics; harden panic surfaces (issues #15, #27); bump 0.1.33". No commit in visible history mentions FEC, forward error correction, or `decode_fec`.
- **S10** — newest_version 0.1.3, max_version 0.2.0, created 2023-02-13, updated 2024-11-21, BSD-3-Clause, "libopus transpiled to rust by c2rust".

## claims

- **C1** — `unsafe-libopus` is a c2rust transpile of libopus 1.3.1, BSD-3-Clause, self-tests against IETF test vectors comparing bit-exact to C 1.3.1 output; its only performance figure ("~20% slower than C") is an informal, methodology-free single-developer claim. [S1, S10]
- **C2** — `unsafe-libopus`'s source tree contains full `celt/` and `silk/` subtrees — structural, not functional, evidence that PLC/FEC/DTX logic was transpiled with the rest. [S1]
- **C3** — `unsafe-libopus` registry shows `max_version` 0.2.0 but `newest_version` 0.1.3, last updated 2024-11-21: no release in ~22 months as of 2026-09-15. [S10]
- **C4** — `opus_rs` is BSD-3-Clause, ported from libopus 1.6, self-labeled "Production-ready", supports `Application::Voip`. [S2]
- **C5** — `opus_rs`'s only public latency evidence is an aggregate Criterion benchmark (20 samples, 100 ms warm-up, 500 ms window) versus libopus 1.6.1 — throughput, not per-20ms-frame or worst-case/jitter. [S2]
- **C6** — `opus_rs`'s wrapper decoder was documented (issue #24, filed 2026-09-05 by a third party) to lack C-equivalent PLC behavior and to expose **no FEC API**. **The issue is CLOSED** (orchestrator-verified). However, no commit in the visible history references issue #24 or mentions FEC; the one PLC-related commit (2026-09-07) hardens PLC _panic surfaces_ and cites issues #15 and #27. On available evidence the FEC gap is **not demonstrated fixed**. [S3, S9] **Revision 3 correction (engram #483, D0 source read):** "no FEC API" is imprecise. The encoder exposes public FEC-request fields (`use_inband_fec`, `packet_loss_perc`, `lib.rs:108,110`), wired into SILK at `lib.rs:640-643`, and the SILK decoder internally contains the LBRR decode machinery (`silk/decode_frame.rs:12,29-30`; `silk/decoder_structs.rs:69-70`; `silk/dec_api.rs:143`). The real gap: `decode_fec` does not exist in the public API and `decode()` never passes `FLAG_DECODE_LBRR`, so the LBRR path is unreachable from outside the crate. This is a **wiring/plumbing gap**, not an absent capability — a smaller upstream contribution than "no FEC API" implied. The PLC-divergence-from-C-reference portion of this claim is untouched by this correction.
- **C7** — `oxideav-opus`'s published crate is an "orphan-rebuild scaffold pending clean-room re-implementation"; the prior full-featured implementation was retired under a clean-room policy, so its README conformance/benchmark claims do not describe installable code. [S4]
- **C8** — On macOS with hardened runtime/notarization, `NSMicrophoneUsageDescription` alone is insufficient; `com.apple.security.device.audio-input` must also be in the code signature or TCC denies silently. [S5, S6]
- **C9** — Tauri 2 wires macOS entitlements via `tauri.conf.json > bundle > macOS > entitlements` referencing an `Entitlements.plist`; the WebView separately requires `allow-jit` and `allow-unsigned-executable-memory`. [S7]
- **C10** — An empty `bundle.icon` array panics the Linux AppImage bundler stage of `tauri build`; not confirmed for macOS/Windows. [S8]
- **C11** — Tauri's Windows Installer docs frame VC++ Redistributable installation as an optional developer-configured NSIS hook rather than an automatic default, suggesting no CRT auto-bundling. Moderate confidence — not an explicit statement either way. [S8]

## contradictions

- `oxideav-opus`'s README (full SILK+CELT+Hybrid encoder, bit-exact/SNR conformance numbers, PLC/FEC/DTX, latency figures) directly contradicts its own registry description ("orphan-rebuild scaffold pending clean-room re-implementation"). The document mixes retired-implementation results with current-scaffold status without separating them.
- `opus_rs`'s "Production-ready" self-label is in tension with issue #24's documented decoder gaps, filed by a third party ten days before access.
- **Revision 1 of this artifact** claimed issue #24 was open and unaddressed. Direct verification shows it CLOSED. Corrected in C6; the underlying FEC gap is nonetheless unrefuted by the commit history.

## uncertainty

- No rigorous per-20ms-frame (single-frame worst-case, jitter, tail) encode/decode number exists for any candidate. **This gap requires an in-repo micro-benchmark and cannot be closed by further research.**
- Whether issue #24 was closed because it was fixed, superseded, or dismissed was not determined; no commit references it.
- Whether `unsafe-libopus` actually exercises PLC/FEC/DTX code paths in its test suite (versus merely containing the transpiled source) is unconfirmed — inferred from source-tree structure only.
- `unsafe-libopus`'s `max_version` 0.2.0 versus `newest_version` 0.1.3 mismatch is unexplained (possible yank or metadata anomaly).
- The technical/legal reason `oxideav-opus`'s prior implementation was retired was not found beyond the project's own brief self-description.
- Whether Tauri 2's default Windows build bundles or requires a separately-installed MSVC CRT was not conclusively confirmed (R7a).
- Whether empty `bundle.icon` breaks macOS/Windows `tauri build` versus only the Linux AppImage stage (R7b).
- `ruopus`, `opus-decoder`, `opuscule`, `ropus`, `opus-codec` were located but not deep-verified for R2–R5. `ruopus`'s docs claim RFC 8251 decoder conformance and libopus/ffmpeg-decodable encoder output, but its CELT module is marked "under construction".

## freshness

- `opus_rs` evidence is very fresh: crate updated 2026-09-07, issue #24 filed 2026-09-05, commit history read 2026-09-15.
- `unsafe-libopus` evidence is stale relative to today: last crate update 2024-11-21, reference baseline libopus 1.3.1 rather than current libopus.
- `oxideav-opus` registry data current (updated 2026-09-01).
- Apple and Tauri documentation accessed live 2026-09-15. `tauri-apps/tauri#9928` was filed 2024-05-31 and is cited for its reproducible root cause, not for currency.

## product_choices

Non-authoritative. Product decisions belong to the orchestrator and the user.

The evidence narrows the already-made pure-Rust decision to a two-way choice with opposite risk profiles:

- **`unsafe-libopus`** — demonstrated bit-exact conformance against IETF vectors, full source-tree coverage, BSD-3-Clause. Risk: unmaintained for ~22 months, pinned to libopus 1.3.1.
- **`opus_rs`** — actively developed, tracks libopus 1.6, BSD-3-Clause. Risk: no conformance demonstration, and documented PLC divergence from the C reference. _(Revision 3: the FEC gap is decoder-side wiring, not an absent API — see C6.)_

Neither has a per-frame latency figure. That number is unobtainable by research and requires a benchmark spike on target hardware.
