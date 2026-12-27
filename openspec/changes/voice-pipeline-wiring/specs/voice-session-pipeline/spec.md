# Delta for Voice Session Pipeline

## ADDED Requirements

### Requirement: RT-Safe Capture Callback

The system MUST capture microphone audio via a cpal input stream built from a config negotiated against `supported_input_configs()`. The capture callback MUST NOT block, acquire a lock, or allocate; it MUST hand samples off to a separate thread via a non-blocking channel only.

#### Scenario: Capture negotiates a supported config

- GIVEN the default input device's `supported_input_configs()`
- WHEN capture starts
- THEN the stream is built with a config drawn from that supported set
- (Automated — integration test against a real or mock device)

#### Scenario: Callback performs only a non-blocking handoff

- GIVEN a running capture stream
- WHEN the callback executes for one buffer
- THEN it only performs a non-blocking send (e.g. `try_send`) and returns, with no lock acquisition or heap allocation
- (Automated — code-path inspection / instrumented test)

### Requirement: Encode-and-Send Pipeline

PCM frames received from capture MUST be encoded via the existing `codec.rs` `VoiceEncoder` and sent as UDP packets framed exactly as `[header_len: u32 BE][bincode(VoiceHeader)][bare Opus payload]`, with header overhead of 62 bytes and payload ≤ 1338 bytes.

#### Scenario: Sent packet matches the frozen wire format

- GIVEN one encoded 20ms Opus frame
- WHEN it is framed for send
- THEN the packet begins with a 4-byte BE header length, followed by a bincode `VoiceHeader` of 62 bytes, followed by the bare Opus bytes with no extra framing
- (Automated — unit test)

#### Scenario: Encoded payload stays within budget

- GIVEN a captured frame at the codec's fixed bitrate
- WHEN encoded
- THEN payload length is ≤ 1338 bytes
- (Automated — unit test, reuses codec.rs guarantee)

### Requirement: Receive-Decode-Mix-Playback Pipeline

Inbound UDP packets MUST be parsed per the same wire format, decoded per-sender via `VoiceDecoder`, summed across all currently-known senders with clipping, and the resulting frame MUST be delivered to a cpal output stream built from a config negotiated against `supported_output_configs()`.

#### Scenario: Two senders are summed with clipping

- GIVEN decoded PCM frames from sender A and sender B for the same interval
- WHEN the mixer combines them
- THEN the output equals their sum, clamped to the valid sample range
- (Automated — unit test)

#### Scenario: Single sender passes through unaltered

- GIVEN only one sender has produced a frame for an interval
- WHEN the mixer runs
- THEN the output equals that sender's decoded frame
- (Automated — unit test)

### Requirement: VoiceSession Lifecycle Shell

A `VoiceSession` MUST own the capture stream, playback stream, and UDP send/recv workers for one joined channel as a single unit. Stopping or dropping it MUST stop capture, stop playback, and stop both UDP directions with no orphaned thread or stream.

#### Scenario: Stopping the session stops every sub-component

- GIVEN a running VoiceSession with active capture, playback, and UDP workers
- WHEN the session is stopped
- THEN capture stops, playback stops, and no further UDP send/recv occurs
- (Automated — integration test)

#### Scenario: State holds exactly one session per join

- GIVEN `state.rs`'s `voice_session` slot
- WHEN a join completes successfully
- THEN the slot holds exactly one VoiceSession scoped to that channel
- (Automated — integration test)
