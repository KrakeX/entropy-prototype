//! Envío y recepción de paquetes UDP de voz al nodo SFU (Selective Forwarding
//! Unit). Framing real, definido en `entropy_protocol::voice` (nunca
//! reimplementado aquí a mano): `[header_len: u32 BE][bincode(VoiceHeader)]
//! [payload]`. El payload de voz va SIEMPRE cifrado E2E
//! (`entropy_protocol::e2e`); solo los paquetes de silencio/keepalive viajan
//! vacíos.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use entropy_protocol::e2e::E2eChannel;
use entropy_protocol::types::{ChannelId, UserId};
use entropy_protocol::voice::{VoiceFlags, VoiceHeader, VoicePacket, VoicePacketError};
use ringbuf::traits::{Consumer, Observer, Producer};
use tokio::sync::mpsc;

use crate::voice::codec::{VoiceDecoder, FRAME_SAMPLES};
use crate::voice::mixer::mix_frames;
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

/// Audio que la tarea de envío toma del micrófono (`None` en las pruebas de red).
pub struct SendAudio {
    /// Lado consumidor del anillo de captura (lo llena el hilo de cpal).
    pub capture: ringbuf::HeapCons<f32>,
    pub encoder: crate::voice::codec::VoiceEncoder,
    /// Estado E2E del canal: sin él no se envía audio (nunca en claro).
    pub e2e: Arc<StdMutex<Option<E2eChannel>>>,
    pub mic_muted: Arc<AtomicBool>,
}

/// Audio que la tarea de recepción entrega a los parlantes (`None` en las pruebas de red).
pub struct RecvAudio {
    /// Lado productor del anillo de reproducción (lo vacía el hilo de cpal).
    pub playback: ringbuf::HeapProd<f32>,
    pub e2e: Arc<StdMutex<Option<E2eChannel>>>,
    /// "Deafen": se sigue recibiendo y descifrando, pero no se reproduce.
    pub deafened: Arc<AtomicBool>,
}

/// Frames en espera por emisor antes de descartar los más viejos (buffer mínimo
/// contra el jitter: 5 × 20 ms = 100 ms).
const MAX_QUEUED_FRAMES_PER_SENDER: usize = 5;

/// Cifra un frame Opus propio y arma el paquete UDP.
///
/// Devuelve `None` si todavía no hay estado E2E (aún no hay canal o se está
/// saliendo): en ese caso el audio NO se envía. Entropy nunca manda voz en claro.
pub fn seal_frame(
    e2e: &StdMutex<Option<E2eChannel>>,
    channel_id: ChannelId,
    self_id: UserId,
    sequence: u32,
    opus: &[u8],
) -> Option<Vec<u8>> {
    let header = VoiceHeader {
        version: 1,
        flags: VoiceFlags::empty().with_encrypted(),
        sequence,
        timestamp_ms: sequence.wrapping_mul(20),
        channel_id,
        sender_id: self_id,
    };
    let mut guard = e2e.lock().unwrap();
    let channel = guard.as_mut()?;
    match channel.seal(&header, opus) {
        Ok(sealed) => Some(pack(&header, &sealed)),
        Err(e) => {
            tracing::warn!(error = %e, "no se pudo cifrar el frame de voz");
            None
        }
    }
}

/// Resultado de procesar un paquete recibido.
#[derive(Debug, PartialEq)]
pub enum Incoming {
    /// Frame Opus descifrado de `sender`.
    Frame { sender: UserId, opus: Vec<u8> },
    /// Paquete descartado, con el motivo (para logs y pruebas).
    Dropped(&'static str),
}

/// Valida y descifra un paquete recibido. Descarta: malformados, propios,
/// silencios, audio en claro (rechazado por política) y los que no se pueden
/// descifrar (sin clave del emisor o alterados).
pub fn open_packet(e2e: &StdMutex<Option<E2eChannel>>, buf: &[u8], self_id: UserId) -> Incoming {
    let Ok((header, payload)) = unpack(buf) else {
        return Incoming::Dropped("malformado");
    };
    if header.sender_id == self_id {
        return Incoming::Dropped("propio");
    }
    if header.flags.is_silence() {
        return Incoming::Dropped("silencio");
    }
    if !header.flags.is_encrypted() {
        return Incoming::Dropped("audio sin cifrar");
    }
    let guard = e2e.lock().unwrap();
    let Some(channel) = guard.as_ref() else {
        return Incoming::Dropped("sin estado E2E");
    };
    match channel.open(&header, &payload) {
        Ok(opus) => Incoming::Frame { sender: header.sender_id, opus },
        Err(_) => Incoming::Dropped("no se pudo descifrar"),
    }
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
pub async fn run_send_task(
    socket: Arc<tokio::net::UdpSocket>,
    channel_id: ChannelId,
    self_id: UserId,
    keepalive_interval_duration: Duration,
    mut shutdown_rx: mpsc::Receiver<()>,
    mut audio: Option<SendAudio>,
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
                // Micrófono → Opus → cifrado → UDP, un frame de 20 ms a la vez.
                let Some(a) = audio.as_mut() else { continue };
                while a.capture.occupied_len() >= FRAME_SAMPLES {
                    let mut pcm = [0.0f32; FRAME_SAMPLES];
                    a.capture.pop_slice(&mut pcm);
                    if a.mic_muted.load(Ordering::Relaxed) {
                        continue; // muteado: se descarta, no se envía
                    }
                    let opus = match a.encoder.encode(&pcm) {
                        Ok(bytes) => bytes.to_vec(),
                        Err(e) => {
                            tracing::warn!(error = %e, "fallo al codificar un frame");
                            continue;
                        }
                    };
                    let Some(packet) = seal_frame(&a.e2e, channel_id, self_id, sequence, &opus) else {
                        continue;
                    };
                    if let Err(e) = socket.send(&packet).await {
                        tracing::warn!(error = %e, "fallo al enviar un frame de voz");
                    }
                    sequence = sequence.wrapping_add(1);
                    last_sent_at = Instant::now();
                }
            }
            _ = keepalive_interval.tick() => {
                if keepalive_due(last_sent_at, Instant::now(), keepalive_interval_duration) {
                    send_silence_packet(&socket, channel_id, self_id, sequence).await;
                    sequence = sequence.wrapping_add(1);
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

/// Tarea de recepción: UDP → descifrado → Opus → cola por emisor; cada 20 ms
/// mezcla un frame de cada emisor y lo entrega a los parlantes.
pub async fn run_recv_task(
    socket: Arc<tokio::net::UdpSocket>,
    self_id: entropy_protocol::types::UserId,
    mut shutdown_rx: mpsc::Receiver<()>,
    mut audio: Option<RecvAudio>,
) {
    let mut mix_interval = tokio::time::interval(std::time::Duration::from_millis(20));
    let mut buf = [0u8; entropy_protocol::constants::MAX_VOICE_PACKET_SIZE];
    let mut decoders: HashMap<UserId, VoiceDecoder> = HashMap::new();
    let mut queues: HashMap<UserId, VecDeque<Vec<f32>>> = HashMap::new();

    loop {
        tokio::select! {
            recv_result = socket.recv_from(&mut buf) => {
                let n = match recv_result {
                    Ok((n, _addr)) => n,
                    Err(e) => {
                        tracing::warn!(error = %e, "udp recv error");
                        continue;
                    }
                };
                let Some(a) = audio.as_ref() else { continue };
                let (sender, opus) = match open_packet(&a.e2e, &buf[..n], self_id) {
                    Incoming::Frame { sender, opus } => (sender, opus),
                    Incoming::Dropped(reason) => {
                        tracing::trace!(reason, "paquete de voz descartado");
                        continue;
                    }
                };
                let decoder = match decoders.entry(sender) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(v) => match VoiceDecoder::new() {
                        Ok(d) => v.insert(d),
                        Err(e) => {
                            tracing::warn!(error = %e, "no se pudo crear el decoder");
                            continue;
                        }
                    },
                };
                let mut pcm = [0.0f32; FRAME_SAMPLES];
                if decoder.decode(&opus, &mut pcm).is_err() {
                    continue;
                }
                let queue = queues.entry(sender).or_default();
                queue.push_back(pcm.to_vec());
                while queue.len() > MAX_QUEUED_FRAMES_PER_SENDER {
                    queue.pop_front();
                }
            }
            _ = mix_interval.tick() => {
                let Some(a) = audio.as_mut() else { continue };
                let frames: Vec<Vec<f32>> = queues.values_mut().filter_map(VecDeque::pop_front).collect();
                if frames.is_empty() || a.deafened.load(Ordering::Relaxed) {
                    continue;
                }
                let mixed = mix_frames(&frames);
                a.playback.push_slice(&mixed);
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
            None,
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
            None,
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

    // -----------------------------------------------------------------
    // E2E: seal_frame / open_packet (pure, no sockets, no audio hardware).
    // -----------------------------------------------------------------

    /// Dos participantes con claves intercambiadas, como tras un join real.
    fn paired_channels() -> (UserId, StdMutex<Option<E2eChannel>>, UserId, StdMutex<Option<E2eChannel>>, ChannelId) {
        use entropy_protocol::auth::{sign_identity_token, signing_key_from_secret, IdentityClaims};
        use entropy_protocol::e2e::{E2eIdentity, KeyExchangePayload};
        let key = signing_key_from_secret("secreto-del-bff-de-pruebas-del-cliente-32").unwrap();
        let channel = ChannelId::new();
        let mk = || {
            let id = UserId::new();
            let identity = E2eIdentity::generate();
            let token = sign_identity_token(&key, &IdentityClaims { sub: id, username: "u".into(), e2e_pk: identity.public_key_b64(), iat: 0, exp: i64::MAX });
            (id, token, E2eChannel::new(identity, id, channel, key.verifying_key()))
        };
        let (a_id, a_tok, mut a) = mk();
        let (b_id, b_tok, mut b) = mk();
        a.accept_peer_token(b_id, &b_tok, 1).unwrap();
        b.accept_peer_token(a_id, &a_tok, 1).unwrap();
        let KeyExchangePayload::SenderKey { wrapped } = a.wrapped_own_key_for(b_id).unwrap() else { panic!() };
        b.accept_sender_key(a_id, &wrapped).unwrap();
        let KeyExchangePayload::SenderKey { wrapped } = b.wrapped_own_key_for(a_id).unwrap() else { panic!() };
        a.accept_sender_key(b_id, &wrapped).unwrap();
        (a_id, StdMutex::new(Some(a)), b_id, StdMutex::new(Some(b)), channel)
    }

    #[test]
    fn sealed_frame_from_a_opens_at_b() {
        let (a_id, a, b_id, b, channel) = paired_channels();
        let packet = seal_frame(&a, channel, a_id, 7, b"opus-frame").expect("a tiene estado E2E");
        let (header, payload) = unpack(&packet).unwrap();
        assert!(header.flags.is_encrypted());
        assert!(!payload.windows(10).any(|w| w == b"opus-frame"), "el audio no viaja en claro");
        assert_eq!(open_packet(&b, &packet, b_id), Incoming::Frame { sender: a_id, opus: b"opus-frame".to_vec() });
    }

    #[test]
    fn without_e2e_state_nothing_is_sent() {
        let empty = StdMutex::new(None);
        assert!(seal_frame(&empty, ChannelId::new(), UserId::new(), 1, b"x").is_none());
    }

    #[test]
    fn plaintext_own_silence_and_tampered_packets_are_dropped() {
        let (a_id, a, b_id, b, channel) = paired_channels();

        let plain = pack(
            &VoiceHeader { version: 1, flags: VoiceFlags::empty(), sequence: 1, timestamp_ms: 0, channel_id: channel, sender_id: a_id },
            b"opus-en-claro",
        );
        assert_eq!(open_packet(&b, &plain, b_id), Incoming::Dropped("audio sin cifrar"));

        let own = seal_frame(&b, channel, b_id, 1, b"mio").unwrap();
        assert_eq!(open_packet(&b, &own, b_id), Incoming::Dropped("propio"));

        let mut tampered = seal_frame(&a, channel, a_id, 2, b"opus").unwrap();
        *tampered.last_mut().unwrap() ^= 0xff;
        assert_eq!(open_packet(&b, &tampered, b_id), Incoming::Dropped("no se pudo descifrar"));

        assert_eq!(open_packet(&b, b"basura", b_id), Incoming::Dropped("malformado"));
    }
}
