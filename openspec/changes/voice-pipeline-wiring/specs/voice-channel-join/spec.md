# Delta for Voice Channel Join

## ADDED Requirements

### Requirement: Real Join Command

`join_voice_channel` MUST resolve its input to a real `entropy_protocol::types::ChannelId` (via channel-name-resolution or literal UUID), send `ClientMessage::JoinChannel` over the existing QUIC connection, and MUST NOT return the placeholder `Err("not implemented")`.

#### Scenario: Join returns a real result for a valid name

- GIVEN an established QUIC connection to a running shard
- WHEN join_voice_channel is invoked with a channel name
- THEN it resolves the name, sends JoinChannel, and returns without the "not implemented" error
- (Automated — integration test against a test shard)

#### Scenario: String-to-ChannelId conversion is internal to the command

- GIVEN a typed channel name string from the frontend
- WHEN join_voice_channel processes it
- THEN the String↔ChannelId conversion happens inside join_voice_channel, not in the frontend caller
- (Automated — unit test on the command boundary)

### Requirement: JoinedChannel Dispatch In The Existing Recv Loop

The existing QUIC receive loop in `connection.rs` MUST be extended in place to match `ServerMessage::JoinedChannel` from `entropy_protocol::messages` and, on receipt, seed the mixer's known-sender set and activate the session's audio pipeline. No second reader task MUST be introduced, and dispatch MUST NOT use `signaling::handler`'s divergent `ServerMessage` enum.

#### Scenario: JoinedChannel activates the pipeline

- GIVEN a VoiceSession created for a pending join
- WHEN the recv loop receives `ServerMessage::JoinedChannel{channel_id, existing_participants, ..}`
- THEN the mixer is seeded with `existing_participants` and the pipeline begins processing
- (Automated — integration test)

#### Scenario: Exactly one reader loop exists

- GIVEN `connection.rs`'s recv loop after this change
- WHEN the module is inspected
- THEN there is exactly one QUIC message reader/dispatch loop
- (Automated — static/code-structure test)

### Requirement: Join-Time Bootstrap Silence Packet

On successful join, the client MUST send one voice packet to the SFU immediately, before any mic-derived frame is available, so the server learns the client's UDP source address.

#### Scenario: Bootstrap packet precedes mic audio

- GIVEN a client has just received JoinedChannel
- WHEN the voice session starts
- THEN a voice packet is sent to the SFU before the first mic-derived frame is sent
- (Automated — integration test)

#### Scenario: Absence of the packet leaves the peer unreachable

- GIVEN the SFU excludes any peer with no known UDP address from its forward set
- WHEN a client never sends a packet after joining
- THEN that client never appears in another peer's forward set
- (Documents the server-side invariant this requirement satisfies; verified against `voice_router.rs`'s existing test)

### Requirement: NAT Keepalive During Silence

While no mic audio is being sent, the client MUST transmit a keepalive voice packet at an interval between 15 and 25 seconds to hold the UDP NAT mapping open.

#### Scenario: Keepalive fires within the window

- GIVEN a joined session with no mic input for over 25 seconds
- WHEN elapsed silence crosses the interval
- THEN at least one packet is sent to the SFU within each 15-25s window
- (Automated — integration/timer test)

#### Scenario: Active mic traffic satisfies the keepalive

- GIVEN mic audio is being encoded and sent at the normal 20ms cadence
- WHEN packets are already flowing
- THEN no separate keepalive-only packet is required
- (Automated — unit test on the keepalive scheduler)

### Requirement: UI Join Trigger

`VoiceChannel.svelte` and/or `ChannelSidebar.svelte` MUST provide a user-actionable, typed-channel-name join trigger that calls `invoke('join_voice_channel', ...)`, replacing the current no-op click state.

#### Scenario: Submitting a typed name invokes the join command

- GIVEN a user types a channel name and submits the join trigger
- WHEN the trigger fires
- THEN `invoke('join_voice_channel', { channelName })` is called
- (Automated — component test)

#### Scenario: Prior no-op state is removed

- GIVEN VoiceChannel.svelte had no click handler before this change
- WHEN this change is applied
- THEN interacting with the join trigger produces an observable command invocation
- (Automated — component test / regression guard)
