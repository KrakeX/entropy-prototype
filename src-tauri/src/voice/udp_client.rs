//! Envío y recepción de paquetes UDP de voz al nodo SFU (Selective Forwarding
//! Unit). Framing real, definido en `entropy_protocol::voice` (nunca
//! reimplementado aquí a mano): `[header_len: u32 BE][bincode(VoiceHeader)]
//! [payload Opus en claro]`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use entropy_protocol::types::{ChannelId, UserId};
use entropy_protocol::voice::{VoiceFlags, VoiceHeader, VoicePacket, VoicePacketError};
use tokio::sync::mpsc;

use crate::voice::session::keepalive_due;

/// Keepalive interval (design.md D4): sits inside the proposal's 15-25s
/// window and well under RFC 4787's 2-minute MUST floor. A `tokio::time::
/// interval` fires on this cadence; whether a packet actually goes out on
/// each tick is gated by `keepalive_due` (task 3.1) so active mic traffic
/// never produces a redundant keepalive-only packet.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(18);

/// Serializa un paquete de voz al framing de wire canónico. Delega
/// completamente en `VoicePacket::to_bytes` — nunca reimplementa el layout
/// a mano (design.md D6). No usado aún en producción fuera de tests — el
/// send task lo invocará al codificar frames reales (Phase 2, S2).
#[allow(dead_code)]
pub fn pack(header: &VoiceHeader, payload: &[u8]) -> Vec<u8> {
    VoicePacket::new(header.clone(), payload.to_vec()).to_bytes()
}

/// Deserializa un paquete de voz desde bytes UDP crudos. Delega completamente
/// en `VoicePacket::from_bytes` — nunca parsea campos individuales a mano
/// (design.md D6).
#[allow(dead_code)]
pub fn unpack(buf: &[u8]) -> Result<(VoiceHeader, Vec<u8>), VoicePacketError> {
    let packet = VoicePacket::from_bytes(buf)?;
    Ok((packet.header, packet.payload))
}

/// Builds and sends one header-only, empty-payload, `is_silence()` packet
/// (design.md D4) — used both for the join-time bootstrap send (task 3.2)
/// and every keepalive send (task 3.3). Never Opus-shaped garbage, never a
/// real encoded silent frame: the SFU relays it verbatim to every peer, so
/// the payload must cost nothing to decode-skip on the receiving end
/// (receiver rule: check `is_silence()` before ever touching the decoder).
/// Send errors are `warn`-logged and dropped, never fatal (#32's UDP
/// policy, mirrored from the rest of this module).
async fn send_silence_packet(
    socket: &tokio::net::UdpSocket,
    channel_id: ChannelId,
    sender_id: UserId,
    sequence: u32,
) {
    let header = VoiceHeader {
        version: 1,
        flags: VoiceFlags::empty().with_silence(),
        sequence,
        timestamp_ms: 0,
        channel_id,
        sender_id,
    };
    let bytes = pack(&header, &[]);
    if let Err(e) = socket.send(&bytes).await {
        tracing::warn!(error = %e, "failed to send silence/keepalive voice packet");
    }
}

/// Send task (design.md D6): sends the D4 join-time bootstrap silence packet
/// once, immediately, before entering the loop (task 3.2 — this MUST happen
/// before any mic-derived frame could possibly leave, which is exactly why
/// it is the first statement here rather than a `select!` branch). Then
/// `select!`s over: a 5ms drain tick (Phase 2/3 audio-drain wiring is out of
/// this slice's scope per design.md's Phase-3 note in `session.rs` — this
/// branch stays an inert placeholder here, same as Phase 1), an
/// `keepalive_interval` tick gated on `keepalive_due` (task 3.1/3.3), and
/// shutdown. `last_sent_at` tracks the most recent voice packet send so an
/// actively-talking session never emits a redundant keepalive.
#[allow(dead_code)]
pub async fn run_send_task(
    socket: Arc<tokio::net::UdpSocket>,
    channel_id: ChannelId,
    self_id: UserId,
    keepalive_interval_duration: Duration,
    mut shutdown_rx: mpsc::Receiver<()>,
) {
    let mut drain_interval = tokio::time::interval(Duration::from_millis(5));
    let mut keepalive_interval = tokio::time::interval(keepalive_interval_duration);

    let mut sequence: u32 = 0;
    send_silence_packet(&socket, channel_id, self_id, sequence).await;
    sequence += 1;
    let mut last_sent_at = Instant::now();

    loop {
        tokio::select! {
            _ = drain_interval.tick() => {
                // Phase 2 (S2)/join-dispatch layer (S3) does not wire the
                // capture ring drain in this slice (join/dispatch/keepalive
                // scope only, per design.md's session.rs Phase-3 note) —
                // pop whole frames from the capture ring, VoiceEncoder::
                // encode, pack(), socket.send() remains a named fast-follow.
            }
            _ = keepalive_interval.tick() => {
                if keepalive_due(last_sent_at, Instant::now(), keepalive_interval_duration) {
                    send_silence_packet(&socket, channel_id, self_id, sequence).await;
                    sequence += 1;
                    last_sent_at = Instant::now();
                }
            }
            _ = shutdown_rx.recv() => {
                tracing::debug!("voice send task received shutdown signal, stopping");
                break;
            }
        }
    }
}

/// Recv task skeleton (design.md D6): `select!`s over `recv_from`, a 20ms mix
/// tick, and shutdown. Phase 1 (S1) shell only — per-sender `VoiceDecoder`
/// staging and mixer flush are Phase 2/3 (S2/S3) scope. Already applies the
/// real wire-format unpack and the self/silence drop rules (design.md D6).
#[allow(dead_code)]
pub async fn run_recv_task(
    socket: Arc<tokio::net::UdpSocket>,
    self_id: entropy_protocol::types::UserId,
    mut shutdown_rx: mpsc::Receiver<()>,
) {
    let mut mix_interval = tokio::time::interval(std::time::Duration::from_millis(20));
    let mut buf = [0u8; entropy_protocol::constants::MAX_VOICE_PACKET_SIZE];

    loop {
        tokio::select! {
            recv_result = socket.recv_from(&mut buf) => {
                match recv_result {
                    Ok((n, _addr)) => match unpack(&buf[..n]) {
                        Ok((header, _payload)) => {
                            if header.sender_id == self_id {
                                continue;
                            }
                            if header.flags.is_silence() {
                                continue;
                            }
                            // Phase 2 (S2): lazily create this sender's
                            // VoiceDecoder, decode into a 960-sample scratch,
                            // stage into the mixer's pending map (D7).
                        }
                        Err(e) => tracing::warn!(error = %e, "malformed voice packet, dropping"),
                    },
                    Err(e) => tracing::warn!(error = %e, "udp recv error"),
                }
            }
            _ = mix_interval.tick() => {
                // Phase 2 (S2): mix all pending frames, push into the
                // playback ring, clear pending (D7).
            }
            _ = shutdown_rx.recv() => {
                tracing::debug!("voice recv task received shutdown signal, stopping");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_header() -> VoiceHeader {
        VoiceHeader {
            version: 1,
            flags: VoiceFlags::empty(),
            sequence: 42,
            timestamp_ms: 1234,
            channel_id: ChannelId::new(),
            sender_id: UserId::new(),
        }
    }

    /// Task 1.2 [Req: Encode-and-Send Pipeline — wire format scenario].
    /// `pack`/`unpack` round-trips every header field and the payload
    /// byte-for-byte, and the framing overhead equals `VoiceHeader::
    /// encoded_len()` — derived, never a hardcoded literal.
    #[test]
    fn pack_unpack_round_trip_preserves_fields_and_overhead() {
        let header = sample_header();
        let payload: Vec<u8> = (0u8..=200).collect();

        let bytes = pack(&header, &payload);
        let framing_overhead = bytes.len() - payload.len();
        assert_eq!(
            framing_overhead,
            header.encoded_len(),
            "pack() framing overhead must equal VoiceHeader::encoded_len(), never a literal"
        );

        let (decoded_header, decoded_payload) = unpack(&bytes).expect("unpack must succeed");
        assert_eq!(decoded_header.version, header.version);
        assert_eq!(decoded_header.flags.0, header.flags.0);
        assert_eq!(decoded_header.sequence, header.sequence);
        assert_eq!(decoded_header.timestamp_ms, header.timestamp_ms);
        assert_eq!(decoded_header.channel_id, header.channel_id);
        assert_eq!(decoded_header.sender_id, header.sender_id);
        assert_eq!(decoded_payload, payload, "payload must round-trip byte-for-byte");
    }

    /// Triangulation for 1.2: a second, differently-shaped header/payload
    /// (non-empty flags, different sequence/ids, empty payload) must also
    /// round-trip with the same derived-overhead invariant.
    #[test]
    fn pack_unpack_round_trip_different_header_and_empty_payload() {
        let header = VoiceHeader {
            version: 3,
            flags: VoiceFlags::empty().with_last(),
            sequence: 999,
            timestamp_ms: 555_000,
            channel_id: ChannelId::new(),
            sender_id: UserId::new(),
        };

        let bytes = pack(&header, &[]);
        assert_eq!(bytes.len(), header.encoded_len(), "empty payload → framing-only length");

        let (decoded_header, decoded_payload) = unpack(&bytes).expect("unpack must succeed");
        assert_eq!(decoded_header.sequence, header.sequence);
        assert_eq!(decoded_header.flags.0, header.flags.0);
        assert!(decoded_payload.is_empty());
    }

    /// Task 1.3 [Req: Encode-and-Send Pipeline]. `unpack` must reject
    /// truncated/malformed buffers with a `VoicePacketError`, never panic.
    #[test]
    fn unpack_rejects_malformed_buffers_without_panicking() {
        let valid = pack(&sample_header(), b"payload");

        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty buffer", vec![]),
            ("shorter than the 4-byte length prefix", vec![0x00, 0x01]),
            (
                "length prefix claims more header bytes than are present",
                {
                    let mut buf = vec![0xFF, 0xFF, 0xFF, 0xFF];
                    buf.extend_from_slice(b"short");
                    buf
                },
            ),
            (
                "header bytes present but not valid bincode for VoiceHeader",
                {
                    let mut buf = 8u32.to_be_bytes().to_vec();
                    buf.extend_from_slice(&[0xDE; 8]);
                    buf
                },
            ),
            ("truncated mid-header of an otherwise valid packet", valid[..valid.len() - 20].to_vec()),
        ];

        for (description, buf) in cases {
            let result = std::panic::catch_unwind(|| unpack(&buf));
            assert!(
                result.is_ok(),
                "unpack() panicked on case {description:?} instead of returning Err"
            );
            assert!(
                result.unwrap().is_err(),
                "unpack() must return Err for malformed input: {description}"
            );
        }
    }

    /// Task 1.4 [Req: Join-Time Bootstrap Silence Packet — packet shape]. A
    /// silence packet round-trips with an empty payload and
    /// `flags.is_silence() == true`.
    #[test]
    fn silence_packet_round_trips_with_empty_payload_and_flag_set() {
        let header = VoiceHeader {
            version: 1,
            flags: VoiceFlags::empty().with_silence(),
            sequence: 0,
            timestamp_ms: 0,
            channel_id: ChannelId::new(),
            sender_id: UserId::new(),
        };

        let bytes = pack(&header, &[]);
        let (decoded_header, decoded_payload) = unpack(&bytes).expect("unpack must succeed");

        assert!(decoded_payload.is_empty(), "silence packet payload must be empty");
        assert!(
            decoded_header.flags.is_silence(),
            "silence packet must round-trip with flags.is_silence() == true"
        );
    }

    /// Triangulation for 1.4: a non-silence packet must round-trip with
    /// `is_silence() == false`, proving the flag is real, not a hardcoded
    /// `true`.
    #[test]
    fn non_silence_packet_round_trips_with_flag_unset() {
        let header = VoiceHeader {
            version: 1,
            flags: VoiceFlags::empty(),
            sequence: 1,
            timestamp_ms: 20,
            channel_id: ChannelId::new(),
            sender_id: UserId::new(),
        };

        let bytes = pack(&header, b"opus-bytes");
        let (decoded_header, _payload) = unpack(&bytes).expect("unpack must succeed");

        assert!(!decoded_header.flags.is_silence());
    }

    // -----------------------------------------------------------------
    // Task 3.2 [Req: Join-Time Bootstrap Silence Packet — bootstrap
    // precedes mic audio]. Real local UDP sockets, no hardware: a client
    // socket connected to a "fake node" socket standing in for the SFU
    // (same established pattern as session.rs's own tests).
    // -----------------------------------------------------------------

    /// The very first packet `run_send_task` ever puts on the wire is the
    /// D4 bootstrap silence packet, sent before the `select!` loop (and
    /// therefore before any drain-branch mic-derived frame could possibly
    /// be sent) is even entered. The drain branch is an inert placeholder
    /// in this slice (join/dispatch/keepalive layer only — the real capture
    /// drain wiring is a named fast-follow, see the doc comment on
    /// `run_send_task`), so this test proves the ordering structurally:
    /// nothing else CAN race the bootstrap send in the current wiring.
    #[tokio::test]
    async fn send_task_sends_bootstrap_silence_packet_before_the_select_loop() {
        let node_socket = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("binding the fake node socket must succeed");
        let node_addr = node_socket.local_addr().expect("local_addr must succeed");

        let client_socket = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("binding the client socket must succeed");
        client_socket
            .connect(node_addr)
            .await
            .expect("connect must succeed");
        let client_socket = Arc::new(client_socket);

        let channel_id = ChannelId::new();
        let self_id = UserId::new();
        let (shutdown_tx, shutdown_rx) = mpsc::channel(1);

        let task = tokio::spawn(run_send_task(
            Arc::clone(&client_socket),
            channel_id,
            self_id,
            Duration::from_secs(60), // far outside this test's window — irrelevant here
            shutdown_rx,
        ));

        let mut buf = [0u8; 1500];
        let (n, _addr) = tokio::time::timeout(Duration::from_secs(2), node_socket.recv_from(&mut buf))
            .await
            .expect("the bootstrap packet must arrive without hanging")
            .expect("recv_from must succeed");

        let (header, payload) = unpack(&buf[..n]).expect("bootstrap packet must unpack");
        assert!(
            header.flags.is_silence(),
            "the very first packet sent must be a silence packet (design.md D4)"
        );
        assert!(payload.is_empty(), "bootstrap silence packet payload must be empty");
        assert_eq!(header.channel_id, channel_id);
        assert_eq!(header.sender_id, self_id);
        assert_eq!(header.sequence, 0, "bootstrap packet consumes sequence 0");

        let _ = shutdown_tx.send(()).await;
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("send task must shut down without hanging")
            .expect("send task must not panic");
    }

    // -----------------------------------------------------------------
    // Task 3.3 [Req: NAT Keepalive During Silence — fires within window].
    // Short injected `keepalive_interval_duration`, never a real 15-25s
    // wall-clock wait.
    // -----------------------------------------------------------------

    /// With no mic traffic (the drain branch is inert in this slice), a
    /// second silence packet — the keepalive — arrives well within the
    /// (short, injected) configured window after the bootstrap packet.
    #[tokio::test]
    async fn send_task_emits_a_keepalive_within_the_configured_silence_window() {
        let node_socket = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("binding the fake node socket must succeed");
        let node_addr = node_socket.local_addr().expect("local_addr must succeed");

        let client_socket = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("binding the client socket must succeed");
        client_socket
            .connect(node_addr)
            .await
            .expect("connect must succeed");
        let client_socket = Arc::new(client_socket);

        let channel_id = ChannelId::new();
        let self_id = UserId::new();
        let (shutdown_tx, shutdown_rx) = mpsc::channel(1);

        let short_window = Duration::from_millis(80);
        let task = tokio::spawn(run_send_task(
            Arc::clone(&client_socket),
            channel_id,
            self_id,
            short_window,
            shutdown_rx,
        ));

        let mut buf = [0u8; 1500];

        // Packet 1: the bootstrap silence packet.
        let (n0, _) = tokio::time::timeout(Duration::from_secs(2), node_socket.recv_from(&mut buf))
            .await
            .expect("bootstrap packet must arrive without hanging")
            .expect("recv_from must succeed");
        let (h0, _) = unpack(&buf[..n0]).expect("bootstrap packet must unpack");
        assert!(h0.flags.is_silence());

        // Packet 2: the keepalive, arriving within (a small multiple of)
        // the injected short window — never the real 15-25s wall-clock D4
        // interval.
        let (n1, _) = tokio::time::timeout(short_window * 10, node_socket.recv_from(&mut buf))
            .await
            .expect("a keepalive packet must arrive within the configured silence window")
            .expect("recv_from must succeed");
        let (h1, payload1) = unpack(&buf[..n1]).expect("keepalive packet must unpack");
        assert!(
            h1.flags.is_silence(),
            "keepalive packets are silence packets per design.md D4"
        );
        assert!(payload1.is_empty());
        assert!(
            h1.sequence > h0.sequence,
            "the keepalive must consume the session's monotonic sequence counter"
        );

        let _ = shutdown_tx.send(()).await;
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("send task must shut down without hanging")
            .expect("send task must not panic");
    }
}
