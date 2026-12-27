# Apply Progress: Client Opus Codec Dependency + macOS Microphone Entitlements

## PR 2 — Codec Adapter Core (this batch)

Work unit: PR 2 — Phase 1 foundation (task 1.1) + Phase 2 codec adapter core (tasks
2.1-2.7), per Review Workload Forecast, Suggested Work Units row 2. Unblocked by
task 0.5's resolution (engram #488, recorded in the PR 1 section below).

### Status: COMPLETE (all assigned tasks 1.1, 2.1-2.7 done)

Task 0.5's escalation was already resolved before this batch started (see the PR 1
section below, updated 2026-09-15): PLC is invocable via a TOC-only `decode` call,
`bitrate_bps` is a real rate control, and FEC stays out of scope. `tasks.md` and
`design.md` were already corrected accordingly before this apply batch began — this
batch only implements against those corrected artifacts, it does not redo 0.5.

### Completed Tasks (PR 2)

- [x] 1.1 — Added `SAMPLE_RATE_HZ=48_000`, `CHANNELS=1`, `FRAME_SAMPLES=960`,
      `MAX_ENCODED_BYTES=1338`, `MAX_CONSECUTIVE_CONCEALED=3` to `codec.rs`. The startup
      assert lives in two places: a standalone unit test
      (`max_encoded_bytes_fits_wire_budget`) and a runtime `anyhow::ensure!` inside
      `VoiceEncoder::new(max_payload)`, both comparing against
      `entropy_protocol::constants::MAX_VOICE_PACKET_SIZE - VoiceHeader::default().encoded_len()`
      — never a hand-duplicated literal.
- [x] 2.1/2.2 — Implemented `VoiceEncoder`/`VoiceDecoder` wrapping `opus_rs::OpusEncoder`/
      `OpusDecoder` per design.md's Interfaces block. `bitrate_bps = 64_000` set explicitly
      at construction. All `opus_rs` `&'static str` errors mapped via
      `.map_err(anyhow::Error::msg).context(..)` before crossing the adapter boundary.
      Removed the old `encode_frame`/`decode_frame` `todo!()` stubs (grepped the whole
      crate first — no external callers; #32 pipeline wiring is out of this change's
      scope). Round-trip test uses RMS-_energy_ comparison, not sample-aligned RMS error:
      Opus's encoder look-ahead/delay shifts the decoded waveform in time within a single
      cold frame, so sample-aligned diffing is dominated by phase mismatch, not quality
      loss — energy conservation is delay-independent and still catches silence/garbage/
      saturation bugs. Triangulated with a second tone (880 Hz/amplitude 0.2 vs. the
      primary 440 Hz/amplitude 0.5).
- [x] 2.3 — Size-bound test: encoded length ≤ `MAX_ENCODED_BYTES`. Structurally
      guaranteed by the fixed `[u8; MAX_ENCODED_BYTES]` scratch buffer (passes
      immediately once written — no RED possible, same category as 2.5/2.7's oversized
      case). Triangulated with a louder, higher-entropy two-tone signal.
- [x] 2.4 — Bare-payload test: `VoiceEncoder::encode` output compared byte-for-byte
      against a freshly constructed raw `opus_rs::OpusEncoder` (identical fixed params
      and `bitrate_bps`) encoding the same input. Identical. Triangulated with a second,
      different tone.
- [x] 2.5 — Interface-inspection test (`no_recovery_api_surface`): scans `codec.rs`'s
      own source (`include_str!`) for `pub fn` declaration lines only (not full-text
      search, so explanatory doc comments mentioning `decode_fec` don't false-positive),
      asserts none names a retransmission/NACK/FEC-decode function, and positively
      asserts `encode`/`decode` ARE present (avoids a vacuous absence-only assertion).
      Run and confirmed passing BEFORE `conceal()` existed, matching task order (2.5
      precedes 2.6 in tasks.md).
- [x] 2.6 — Implemented `VoiceDecoder::conceal()`: synthesizes a 1-byte TOC-only
      packet from the last successfully decoded frame's TOC byte and calls `decode()`
      with it — never an empty slice (that path is the frozen D0 regression, PR 1),
      never `decode_fec` (doesn't exist in `opus_rs`'s public API). RED confirmed via
      `E0599: no method named conceal` before implementation. Triangulated: conceal()
      after a real prior frame produces non-silent (real PLC) output; conceal() with NO
      prior frame returns `Err` rather than guessing a TOC byte.
- [x] 2.7 — `decode` rejects any result whose sample count ≠ `FRAME_SAMPLES`. The
      `n == FRAME_SAMPLES` check was already present from 2.2 (structural, no new RED
      possible). Two triangulated cases: an oversized (40 ms/1920-sample) hand-built
      TOC-byte packet (RFC 6716 §3.1 Table 2, SILK-only/NB/40ms = config 2) is rejected
      by `opus_rs`'s own `frame_size < decoded_total` guard _before_ touching the output
      buffer — proves "not an overrun," not just "returns Err"; an undersized (10 ms/
      480-sample) packet decodes `Ok` at the `opus_rs` layer (which zero-fills the rest)
      but is rejected by the adapter's own sample-count check — the specific case that
      check exists for. The oversized packet required hand-building the TOC byte because
      `opus_rs`'s automatic mode selection at 48 kHz/Voip never produces a >20 ms frame
      through the encoder itself (fullband bandwidth forces Hybrid mode, which supports
      only 10/20 ms) — confirmed empirically after two failed encoder-based attempts
      (first at default bitrate hit `Unsupported frame size for CELT-only mode`, then at
      a lowered bitrate hit `Unsupported frame size for Hybrid mode`).

### Deviation note: task-order correction during implementation

Two tasks were initially over-implemented ahead of their own RED step (VoiceEncoder/
VoiceDecoder written in full — including `conceal()` — while only working task 1.1's
GREEN), which would have produced false RED→GREEN evidence for 2.2 and 2.6. Both were
caught and corrected before proceeding: the premature code was stripped back out, the
correct RED test was written and run to confirm a real compile failure for the right
reason, then the implementation was re-added as a genuine GREEN. No test evidence in
this document represents a fabricated or skipped RED step.

### Files Changed (PR 2)

| File                           | Action                 | What                                                                                                                                                                                                                                                                                                                                                                                                           |
| ------------------------------ | ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `src-tauri/src/voice/codec.rs` | Modified               | Removed `encode_frame`/`decode_frame` `todo!()` stubs; added 5 constants (task 1.1), `VoiceEncoder`/`VoiceDecoder` structs + impls (2.1-2.2, 2.6), and a new `#[cfg(test)] mod adapter_core` with 15 tests (13 new Phase 1/2 tests + the pre-existing 3 D0 probe tests in the separate, untouched `d0_plc_probe` module — safety net confirmed passing before and after). `+641/-8` lines (`git diff --stat`). |
| `src-tauri/Cargo.toml`         | Verified, not re-added | `opus-rs = "=0.1.33"` already present from PR 1; confirmed present, made no change.                                                                                                                                                                                                                                                                                                                            |

### Work Unit Evidence (PR 2)

| Evidence                                          | Value                                                                                                                                                                                                             |
| ------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Focused test command and exact result             | `cargo test -p entropy-client voice::codec::` → 15 passed, 0 failed (`cargo test -p entropy-client --manifest-path src-tauri/Cargo.toml voice::codec::` from repo root gives the same result)                     |
| Runtime harness command/scenario and exact result | N/A — pure Rust unit tests, no audio hardware (matches Suggested Work Units row 2: "N/A — pure unit tests")                                                                                                       |
| Rollback boundary                                 | Revert the adapter methods/structs and the new `adapter_core` test module in `codec.rs`; restore the two `todo!()` stubs. Independent of PR 1's `d0_plc_probe` module (untouched) and of Phase 3/4 (not started). |

### TDD Cycle Evidence (Strict TDD Mode, PR 2)

| Task    | Test File                                                                                                     | Layer              | Safety Net                       | RED                                                                                                              | GREEN                                                                                                                     | TRIANGULATE                                                                                                                  | REFACTOR                                   |
| ------- | ------------------------------------------------------------------------------------------------------------- | ------------------ | -------------------------------- | ---------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------ |
| 1.1     | `codec.rs::adapter_core::max_encoded_bytes_fits_wire_budget`                                                  | Unit               | ✅ 3/3 (D0 tests, pre-batch)     | ✅ `E0425: cannot find value MAX_ENCODED_BYTES`                                                                  | ✅ Passed                                                                                                                 | ➖ Skipped: purely structural constant defs + one assert, no branching, single possible output                               | ➖ None needed                             |
| 2.1/2.2 | `codec.rs::adapter_core::encode_decode_round_trip{,_different_tone}`                                          | Unit               | ✅ 1/1 (task 1.1 test, pre-step) | ✅ `E0433: cannot find type VoiceEncoder/VoiceDecoder`                                                           | ✅ Passed (after correcting an energy-vs-sample-aligned RMS tolerance — see below)                                        | ✅ 2 cases (440 Hz/0.5 amp, 880 Hz/0.2 amp)                                                                                  | ✅ Extracted `test_tone()`/`rms()` helpers |
| 2.3     | `codec.rs::adapter_core::encoded_size_within_budget{,_louder_signal}`                                         | Unit               | ✅ 5/5                           | N/A — structural (buffer-size-bounded by construction)                                                           | ✅ Passed immediately                                                                                                     | ✅ 2 cases (quiet tone, louder two-tone signal)                                                                              | ➖ None needed                             |
| 2.4     | `codec.rs::adapter_core::encode_output_matches_raw_opus_rs_bytes{,_different_input}`                          | Unit               | ✅ 8/8                           | ✅ Written against real production code (adapter vs. fresh raw `opus_rs` encoder)                                | ✅ Passed                                                                                                                 | ✅ 2 cases (440 Hz tone, 220 Hz tone)                                                                                        | ➖ None needed                             |
| 2.5     | `codec.rs::adapter_core::no_recovery_api_surface`                                                             | Unit (source-scan) | ✅ 9/9                           | N/A — validation-only task, no missing production code to fail against; confirmed run BEFORE `conceal()` existed | ✅ Passed                                                                                                                 | ➖ Single: one source-scan test with positive (encode/decode present) + negative (no forbidden names) assertions in one test | ➖ None needed                             |
| 2.6     | `codec.rs::adapter_core::conceal_after_prior_frame_produces_full_frame`, `conceal_without_prior_frame_errors` | Unit               | ✅ 10/10                         | ✅ `E0599: no method named conceal`                                                                              | ✅ Passed                                                                                                                 | ✅ 2 cases (with prior frame → real PLC content; without prior frame → Err)                                                  | ➖ None needed                             |
| 2.7     | `codec.rs::adapter_core::decode_rejects_oversized_frame`, `decode_rejects_undersized_frame`                   | Unit               | ✅ 12/12                         | N/A — structural (the `n == FRAME_SAMPLES` check from 2.2 already covers this)                                   | ✅ Passed (after 2 failed attempts to build the oversized packet via the real encoder — settled on a hand-built TOC byte) | ✅ 2 cases (oversized/40ms rejected pre-buffer by `opus_rs`; undersized/10ms rejected by the adapter's own check)            | ➖ None needed                             |

### Test Summary (PR 2)

- **Total tests written this batch**: 13 (12 assertive + `no_recovery_api_surface`'s source-scan)
- **Total tests passing**: 15 (13 new + 3 pre-existing D0 tests, unchanged)
- **Layers used**: Unit (15), Integration (0), E2E (0)
- **Approval tests** (refactoring): None — no refactoring tasks, only new code
- **Pure functions created**: 2 test helpers (`test_tone()`, `rms()`); `VoiceEncoder`/
  `VoiceDecoder` are stateful adapters by design (wrap codec state), not pure

### Workload / PR Boundary (PR 2)

- Mode: chained PR slice (`feature-branch-chain`, continuing PR 1's chain strategy)
- Current work unit: Unit 2 — "Codec adapter core (round-trip/size/bare-payload/
  no-recovery-API)" (PR 2)
- Boundary: starts from PR 1's `todo!()` stubs (removed) and PR 1's untouched
  `d0_plc_probe` module; ends at a fully implemented, tested `VoiceEncoder`/
  `VoiceDecoder` with no wiring into the send/recv tasks (that remains #32's job)
- Estimated review budget impact: **`codec.rs` alone is +641/-8 (649 changed lines)
  for this PR — over the 400-line default budget and over this file's own ~250-320
  estimate in the Review Workload Forecast.** This was not shrunk to hit the budget
  per the apply skill's explicit instruction not to delete comments, docs, tests, or
  compress code to fit a target; the size reflects 7 production methods/functions
  plus 13 triangulated tests each carrying an explanatory doc comment (mandated by
  Strict TDD's assertion-quality rules — every assertion documents _why_ it's real,
  not trivial). **Recommendation: `size:exception` for PR 2**, or split PR 2 itself
  into two smaller PRs (e.g., 2.1-2.4 encode/decode/size/bare-payload vs. 2.5-2.7
  interface-guard/conceal/reject-wrong-count) if the maintainer prefers to stay
  under 400 — that split was not done here because tasks.md's Suggested Work Units
  table assigned all of 2.1-2.7 to one PR 2 and did not ask for a further split.

---

## PR 1 — D0 Blocking Gate (prior batch)

Work unit: PR 1 — Phase 0, D0 blocking gate (per Review Workload Forecast, Suggested Work Units row 1).

### Status: BLOCKED at Phase 0 boundary — escalation required (task 0.5)

> **Update (2026-09-15, recorded in the PR 2 section above):** task 0.5 was resolved
> (engram #488) — PLC is invocable via a TOC-only `decode` call, `bitrate_bps` is a
> real rate control, FEC stays out of scope. Phase 1.1 and Phase 2 (2.1-2.7) are now
> DONE — see the "PR 2 — Codec Adapter Core" section above. The rest of this PR 1
> section is preserved unchanged as the historical record of the D0 gate and the
> escalation that led to that resolution; its "Remaining Tasks" list below is
> superseded by PR 2's status for 1.1/2.1-2.7 specifically.

D0 outcome is **B** (`decode(&[], 960, &mut out)` returns `Err`, no panic). Per design.md D0 and
this work unit's brief, outcome B/C makes task 0.5 mandatory and blocking: all Phase 1–4 codec
work beyond this gate STOPS pending the user's decision. Entitlement work (Phase 1.2–1.4, Phase 5)
is independent of D0 and remains unblocked, but was not implemented in this batch — it is out of
this PR's slice (PR 1 = D0 gate only, per Suggested Work Units).

## Completed Tasks

- [x] 0.1 — Added `opus-rs = "=0.1.33"` to `src-tauri/Cargo.toml`. Resolved crates.io package name
      is `opus-rs` (hyphen), not the design's literal guess `opus_rs` (that's the Rust `use`/docs.rs
      path, translated automatically by Cargo). Verified via `cargo info opus-rs` /
      `cargo add opus-rs@=0.1.33`. `cargo build --lib -p entropy-client` succeeds; the crate pulls no
      `cc`/build.rs — no C toolchain required.
- [x] 0.2 — Wrote `d0_plc_probe` as a `#[test]` in `src-tauri/src/voice/codec.rs`
      (`voice::codec::d0_plc_probe` module), calling exactly `OpusDecoder::new(48_000, 1)` then
      `decode(&[], 960, &mut out)` wrapped in `std::panic::catch_unwind`. Ran
      `cargo test --lib -p entropy-client d0_ -- --nocapture`.
      **Result: OUTCOME B** — `Err("Input packet empty")`. No panic.
- [x] 0.3 — Paired bitrate-CTL investigation: searched the downloaded `opus-rs-0.1.33` source under
      `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/opus-rs-0.1.33/src/lib.rs` (not docs.rs,
      per the 1.68%-documented caveat).
      **FOUND**: `OpusEncoder` has a public, wired field `pub bitrate_bps: i32` (`lib.rs:104`; default
      `64000` set in `OpusEncoder::new` at `lib.rs:398`; clamped `[500, 3_000_000]` at `lib.rs:489`;
      consumed by internal rate computations at `lib.rs:507,574,...`). This is a genuine, settable
      bitrate control absent from the documented surface.
      **ALSO FOUND** (adjacent, relevant to the escalation bundle, not required by 0.3 alone):
      `pub use_inband_fec: bool` and `pub packet_loss_perc: i32` (`lib.rs:108,110`; defaults `false`/`0`
      at `lib.rs:401-402`), wired into SILK's `lbrr_enabled` / `use_in_band_fec` at `lib.rs:640-643`.
      This is a public, wired encoder-side FEC toggle — it contradicts research C6's "no FEC API" as
      currently recorded, and materially changes the escalation bundle's second gap.
- [x] 0.4 — Classified D0 as **Outcome B** and froze it into a permanent regression test,
      `d0_plc_probe_frozen_regression`, asserting `decode(&[], 960, &mut out) == Err("Input packet
  empty")` with an explanatory failure message pointing back at the D0 investigation.
      `cargo test --lib -p entropy-client d0_ -- --nocapture`: **3 passed, 0 failed** (`d0_plc_probe`,
      `d0_plc_probe_frozen_regression`, and the supplementary probe below).

## Escalation Raised, Task 0.5 (unchecked — awaiting user decision)

Per design.md D0/"The pattern behind D0", all related gaps are escalated together, not
one-at-a-time. This batch's investigation REVISES two of the three original gap premises:

1. **PLC via the literal D0 call (`decode(&[], ..)`): NOT invocable.** Confirmed Outcome B,
   `Err("Input packet empty")`, returned unconditionally before any TOC parsing
   (`opus-rs-0.1.33/src/lib.rs:1167-1169`).
2. **Supplementary finding — PLC via a DIFFERENT call shape IS invocable.** A follow-up
   diagnostic test, `d0_supplementary_toc_only_probe` (not a required task, added for honest
   evidence per the "search the source" mandate), calls `decode(&[toc], 960, &mut out)` with a
   real 1-byte TOC-only packet (same TOC byte a real encoded frame would carry) after priming the
   decoder with one successfully decoded frame. **Result: `Ok(960)`** — a real internal PLC path
   (`lost_frame`/`lost_flag` → `FLAG_PACKET_LOST` into the SILK/CELT decoders,
   `opus-rs-0.1.33/src/lib.rs:1177-1180,1454,1626`) IS reachable, just not through a fully empty
   slice. This is evidence, not a decision: the adapter's actual call shape (whether it can/should
   synthesize a TOC-only packet for a lost frame) is a Phase 2+ design question blocked on the
   user's answer below, and this test is explicitly NOT a frozen contract.
3. **No FEC API: REVISED — a public FEC-adjacent toggle exists.** `OpusEncoder::use_inband_fec` /
   `packet_loss_perc` are public and wired into SILK's LBRR path (task 0.3 above). Whether this is
   usable as a genuine FEC mechanism from this adapter (and whether the decoder side can consume
   redundant/LBRR data — not yet investigated) is unresolved and belongs in the same decision.
4. **No visible bitrate control: REVISED — a public bitrate field exists.** `bitrate_bps` (task 0.3
   above). The design's 160-byte hard-cap-as-rate-control workaround may no longer be the only
   lever; this changes D2's premise too.
5. Named alternative unchanged: `unsafe-libopus` (c2rust transpile of the full `celt`/`silk` trees
   including PLC), ~22 months without a release.

**Decision needed from the user**: given that the literal D0 experiment is Outcome B, but source
review surfaces a differently-shaped decode call that does invoke PLC, and both the "no FEC" and
"no bitrate control" premises from the design are contradicted by public, wired fields in the same
source — does the user want to (a) re-run D0/D2 investigation against these revised premises before
resuming Phase 2+, (b) proceed with the empty-slice-only PLC-unavailable position as literally
specified regardless of the supplementary finding, or (c) something else? **This has not been
decided. All Phase 2–4 codec work remains STOPPED pending that answer.**

## Files Changed

| File                                               | Action          | What                                                                                                                                                                                                                                                                                                                                                      |
| -------------------------------------------------- | --------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `src-tauri/Cargo.toml`                             | Modified        | Added `opus-rs = "=0.1.33"` (replaced the commented `audiopus` line). Did not touch the unrelated, already-modified `entropy-protocol` path line.                                                                                                                                                                                                         |
| `src-tauri/Cargo.lock`                             | Modified (auto) | Dependency resolution for `opus-rs` and its transitive deps.                                                                                                                                                                                                                                                                                              |
| `src-tauri/src/voice/codec.rs`                     | Modified        | Added `#[cfg(test)] mod d0_plc_probe` with 3 tests: `d0_plc_probe` (exploratory), `d0_plc_probe_frozen_regression` (task 0.4 freeze), `d0_supplementary_toc_only_probe` (evidence for escalation, not a required/frozen task). No production code added — `encode_frame`/`decode_frame` stubs are untouched, per scope (Phase 2 is a separate work unit). |
| `openspec/changes/client-codec-packaging/tasks.md` | Modified        | Marked 0.1–0.4 `[x]` with evidence notes; 0.5 left `[ ]` with an explicit "escalation raised, awaiting answer" note.                                                                                                                                                                                                                                      |

## Work Unit Evidence

| Evidence                                          | Value                                                                                                                                                                  |
| ------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Focused test command and exact result             | `cargo test --lib -p entropy-client d0_ -- --nocapture` → 3 passed, 0 failed                                                                                           |
| Runtime harness command/scenario and exact result | N/A — pure Rust unit tests, no audio hardware (matches Suggested Work Units row 1)                                                                                     |
| Rollback boundary                                 | Revert the `opus-rs` dependency line in `Cargo.toml` (and regenerate `Cargo.lock`) and remove the `d0_plc_probe` module from `codec.rs`; independent of any other file |

## TDD Cycle Evidence (Strict TDD Mode)

| Task                  | RED                                                                                                                                                                                                                   | GREEN                                             | REFACTOR                               |
| --------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------- | -------------------------------------- |
| 0.2 exploratory probe | N/A — exploratory characterization test, not a spec-driven behavior test (task explicitly marked "(automated, exploratory)")                                                                                          | Test written, ran, observed and printed Outcome B | `cargo fmt` applied to `codec.rs` only |
| 0.4 frozen regression | Test asserting `Err("Input packet empty")` written against the already-observed real behavior (there is no "failing first" for a characterization freeze — the assertion IS the freeze of an already-run observation) | Test passes against real `opus-rs` 0.1.33         | `cargo fmt` applied                    |

Note: 0.2/0.4 are investigation/freeze tasks, not new-behavior TDD cycles — task 0.2 is explicitly
tagged "(automated, exploratory)" in tasks.md, not RED/GREEN. This is recorded here rather than
silently treated as a standard RED→GREEN cycle.

## Remaining Tasks (this change, not this PR)

- [ ] 0.5 — awaiting user decision (see Escalation above)
- [ ] Phase 1.1 (codec constants) — blocked behind 0.5 for the same file (`codec.rs`)
- [ ] Phase 1.2–1.4 (entitlements) — independent of D0, NOT implemented in this batch (separate PR
      4 per Suggested Work Units; out of this PR 1 slice)
- [ ] Phase 2–4 (codec adapter, loss policy, panic safety) — BLOCKED on 0.5
- [ ] Phase 5 (entitlement verification) — independent, not implemented in this batch
- [ ] Phase 6 (cross-change follow-up notes) — not implemented in this batch

## Workload / PR Boundary

- Mode: chained PR slice (`feature-branch-chain`, per orchestrator brief)
- Current work unit: Unit 1 — "D0 gate + `opus_rs` dependency" (PR 1)
- Boundary: starts from the pre-existing `todo!()` codec stubs (untouched) and ends at the frozen
  D0 regression test; no Phase 1–4 production code was written
- Estimated review budget impact: small — `Cargo.toml` +1 line, `codec.rs` +~150 lines (tests +
  comments only), well under the 400-line budget for this slice
