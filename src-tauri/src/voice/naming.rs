//! Client-side, deterministic name→`ChannelId` derivation (design.md D8).
//!
//! Pure and I/O-free: no network call, no server round-trip, no mutable
//! shared state. Two independent clients typing the same channel name must
//! derive the identical `ChannelId` with zero coordination — this is what
//! makes typed-name join (G2) work without a channel directory.

use uuid::Uuid;

/// Derived, never magic: re-computing this expression anywhere reproduces
/// the namespace. Not a frozen literal, so there is no constant to
/// transcribe wrongly. `NAMESPACE_DNS` over the DNS-shaped label
/// `voice.entropy.chat` is the RFC 4122 §4.3 intended use for UUID v5.
fn voice_channel_namespace() -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_DNS, b"voice.entropy.chat")
}

/// Trim leading/trailing whitespace, then Unicode-aware lowercase
/// (`str::to_lowercase`). No other normalization is performed: internal
/// whitespace is never collapsed, punctuation is never stripped
/// (`specs/channel-name-resolution/spec.md` — Normalized Derivation).
pub fn normalize_channel_name(name: &str) -> String {
    name.trim().to_lowercase()
}

/// Derives a deterministic `ChannelId` from a typed channel name (design.md
/// D8). Pure: no I/O, no network access, callable and testable in
/// isolation.
pub fn channel_id_from_name(name: &str) -> entropy_protocol::types::ChannelId {
    entropy_protocol::types::ChannelId::from_uuid(Uuid::new_v5(
        &voice_channel_namespace(),
        normalize_channel_name(name).as_bytes(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------
    // Task 4.1 [Req: Deterministic Client-Side UUID v5 Derivation, Pure
    // Function No I/O]
    // -----------------------------------------------------------------

    #[test]
    fn same_name_yields_identical_channel_id_across_independent_calls() {
        let a = channel_id_from_name("Competitivo");
        let b = channel_id_from_name("Competitivo");
        assert_eq!(a, b, "two independent derivations of the same name must be equal");
    }

    #[test]
    fn distinct_names_yield_distinct_channel_ids() {
        let a = channel_id_from_name("Competitivo");
        let b = channel_id_from_name("Practica");
        assert_ne!(a, b, "distinct channel names must derive distinct ChannelIds");
    }

    #[test]
    fn resolution_requires_no_io_and_no_network_access() {
        // Pure computation, callable directly with no server fixture, no
        // QUIC connection, no async runtime.
        let id = channel_id_from_name("no-server-needed");
        assert_eq!(id, channel_id_from_name("no-server-needed"));
    }

    // -----------------------------------------------------------------
    // Task 4.2 [Req: Normalized Derivation — Trim + Lowercase]. NORMALIZATION
    // EQUALITY scenarios (not exact-string inequality) — kept behavior per
    // tasks.md's 2026-09-15 spec/design conflict resolution.
    // -----------------------------------------------------------------

    #[test]
    fn trailing_whitespace_does_not_change_the_result() {
        assert_eq!(
            channel_id_from_name("Lobby"),
            channel_id_from_name("lobby "),
            "\"Lobby\" and \"lobby \" (trailing space) must derive the same ChannelId"
        );
    }

    #[test]
    fn leading_trailing_whitespace_and_case_together_do_not_change_the_result() {
        // design.md D8's own golden example.
        assert_eq!(
            channel_id_from_name("  Competitivo "),
            channel_id_from_name("competitivo"),
            "\"  Competitivo \" and \"competitivo\" must derive the same ChannelId"
        );
    }

    #[test]
    fn internal_whitespace_is_preserved_not_collapsed() {
        assert_ne!(
            channel_id_from_name("voice chat"),
            channel_id_from_name("voicechat"),
            "internal whitespace must never be collapsed — only leading/trailing trim + lowercase apply"
        );
    }

    #[test]
    fn normalize_channel_name_trims_and_lowercases_only() {
        assert_eq!(normalize_channel_name("  Competitivo "), "competitivo");
        assert_eq!(normalize_channel_name("Lobby"), "lobby");
        assert_eq!(normalize_channel_name("lobby "), "lobby");
        assert_eq!(
            normalize_channel_name("voice chat"),
            "voice chat",
            "internal whitespace must survive normalization untouched"
        );
    }

    // -----------------------------------------------------------------
    // Task 4.3: golden literal pinning the derived namespace UUID, so a
    // future edit to the `voice.entropy.chat` label is a visible test
    // failure rather than a silent split-brain between old and new clients.
    // -----------------------------------------------------------------

    #[test]
    fn voice_channel_namespace_matches_the_pinned_golden_literal() {
        // Independently computed via Python's stdlib `uuid.uuid5` (RFC 4122
        // compliant, cross-checked against the Rust `uuid` crate's own
        // NAMESPACE_DNS constant) for
        // `uuid.uuid5(uuid.NAMESPACE_DNS, "voice.entropy.chat")`. Pinned as
        // a frozen literal so editing the `voice.entropy.chat` label (or
        // swapping the namespace) is a visible test failure, not a silent
        // split-brain where old and new clients derive different channels
        // for the same typed name.
        let golden: Uuid = "67b12f7a-d216-5210-9dca-09eec957bc3b"
            .parse()
            .expect("golden literal must itself be a valid UUID");
        assert_eq!(
            voice_channel_namespace(),
            golden,
            "voice_channel_namespace() must equal the pinned golden UUID; if this fails on \
             purpose because the label changed, update the golden literal deliberately"
        );
    }
}
