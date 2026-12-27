# Delta for Opus Codec Binding

## ADDED Requirements

### Requirement: Pure-Rust Opus Dependency, Version-Pinned

The system MUST depend on `opus_rs` (restsend, pure Rust, BSD-3-Clause) as the sole Opus implementation, with an exact version pin (pre-1.0). Building MUST NOT require a C toolchain or system `libopus`.

#### Scenario: Build succeeds with no C toolchain

- GIVEN `Cargo.toml` declares `opus_rs`
- WHEN `cargo build` runs without a C compiler or `libopus` present
- THEN the build succeeds
- (Automated)

#### Scenario: Version is exactly pinned

- GIVEN `opus_rs` is pre-1.0
- WHEN `Cargo.toml` is inspected
- THEN the version is an exact pin, not a caret/range
- (Automated — static check)

### Requirement: Fixed, Non-Configurable Encoding Parameters

Encode/decode MUST use 48 kHz, 20 ms frames, mono, 64 kbps, `Application::Voip`. These MUST NOT be runtime-configurable.

#### Scenario: Encoder uses fixed parameters

- GIVEN a 20 ms mono 48 kHz PCM frame
- WHEN `codec::encode` runs
- THEN the encoder is configured at 48 kHz/mono/64 kbps/Voip
- (Automated — unit test)

### Requirement: Round-Trip Correctness Within Payload Budget

`encode`/`decode` MUST round-trip a PCM frame correctly, and encoded output MUST NOT exceed `MAX_VOICE_PAYLOAD_SIZE` (1338 bytes).

#### Scenario: Round-trip preserves frame

- GIVEN a synthetic 20 ms/48 kHz/mono PCM frame
- WHEN it is encoded then decoded
- THEN decode succeeds and returns a frame of equal sample count
- (Automated — unit test)

#### Scenario: Encoded size within budget

- GIVEN the same frame at 64 kbps
- WHEN encoded
- THEN output length is ≤ 1338 bytes
- (Automated — unit test)

### Requirement: Bare Opus Payload, No Voice-Path Crypto

Per the frozen wire contract, the codec MUST produce/consume raw Opus bytes only — no encryption, authentication, or extra framing.

#### Scenario: Output matches raw encoder bytes

- GIVEN a PCM frame is encoded
- WHEN output is compared to `opus_rs`'s raw encoder bytes
- THEN they are identical
- (Automated — unit test)

### Requirement: PLC-Only Concealment, No Recovery Mechanism

`opus_rs` exposes no FEC API. The system MUST rely solely on its built-in PLC for a missing frame, and MUST NOT implement retransmission, FEC, or any packet-recovery mechanism. Jitter-buffer depth MUST NOT be treated as a loss-compensation mechanism.

#### Scenario: Missing frame triggers PLC

- GIVEN a decoder with prior successfully decoded frames
- WHEN `decode` is called for an interval with no received data
- THEN it returns a PLC-generated frame without error
- (Automated — unit test; verifies PLC invocation, not recovered content)

#### Scenario: No recovery API exists

- GIVEN the codec module's public interface
- WHEN inspected
- THEN no retransmission-request, NACK, or FEC-decode function exists
- (Automated — interface inspection test)

### Requirement: Loss and Concealment Instrumentation

The system MUST count lost frames and PLC-concealed frames per session and expose these as observable metrics.

#### Scenario: Concealed-frame counter is accurate

- GIVEN a sequence of 10 frames with 3 missing
- WHEN the receive path processes them
- THEN the concealed-frame counter reads exactly 3
- (Automated — unit test)

#### Scenario: Loss rate is derivable

- GIVEN known concealed and total frame counts
- WHEN the loss-rate metric is read
- THEN it equals concealed/total
- (Automated — unit test)
