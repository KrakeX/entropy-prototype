# Delta for Channel Name Resolution

## ADDED Requirements

### Requirement: Deterministic Client-Side UUID v5 Derivation

The system MUST derive a channel's `ChannelId` from a typed channel name using UUID v5 (`Uuid::new_v5`) against one fixed, hardcoded namespace UUID, so that any two clients deriving from the identical name string always produce the identical `ChannelId`, with no server round-trip or coordination.

#### Scenario: Same name yields identical ChannelId across clients

- GIVEN two independent clients each typing the exact same channel name string
- WHEN each derives a ChannelId via the resolution function
- THEN both derived ChannelId values are equal
- (Automated — unit test comparing two independent calls)

#### Scenario: Different names yield different ChannelId

- GIVEN two distinct channel name strings
- WHEN each is resolved
- THEN the resulting ChannelId values differ
- (Automated — unit test)

### Requirement: Pure Function, No I/O

Name resolution MUST be a pure function with no network call, no server dependency, and no mutable shared state; it MUST be callable and testable in isolation.

#### Scenario: Resolution succeeds with no server connection

- GIVEN no QUIC connection is established
- WHEN the resolution function is called directly with a name string
- THEN it returns a ChannelId with no network access attempted
- (Automated — unit test, no server fixture needed)

### Requirement: Normalized Derivation — Trim + Lowercase

Before deriving the UUID v5, the function MUST normalize the raw input by trimming leading/trailing whitespace and lowercasing via Rust's Unicode-aware `str::to_lowercase()`, so two clients typing the same name with incidental case or whitespace differences land in the same channel. No other normalization (e.g. internal whitespace collapsing, punctuation stripping) is performed.

#### Scenario: Trailing whitespace does not change the result

- GIVEN the names "Lobby" and "lobby " (trailing space)
- WHEN both are resolved
- THEN the two ChannelId values are equal

#### Scenario: Leading/trailing whitespace and case together do not change the result

- GIVEN the names " Competitivo " and "competitivo"
- WHEN both are resolved
- THEN the two ChannelId values are equal
- (Automated — unit test; matches design.md D8's golden example)

#### Scenario: Internal whitespace is preserved, not collapsed

- GIVEN the names "voice chat" and "voicechat"
- WHEN both are resolved
- THEN the two ChannelId values differ
- (Automated — unit test; only leading/trailing trim + lowercase are applied, never internal whitespace collapsing)
