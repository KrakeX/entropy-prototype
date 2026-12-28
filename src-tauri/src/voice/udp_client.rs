//! Envío y recepción de paquetes UDP de voz al nodo SFU (Selective Forwarding
//! Unit). Framing real, definido en `entropy_protocol::voice` (nunca
//! reimplementado aquí a mano): `[header_len: u32 BE][bincode(VoiceHeader)]
//! [payload]`. El payload de voz va SIEMPRE cifrado E2E
//! (`entropy_protocol::e2e`).
//!
//! Antes de la voz, la dirección UDP se enlaza con el nodo
//! (`entropy_protocol::voice_bind`): el nodo no aprende direcciones de los
//! paquetes de voz, solo reenvía desde y hacia la dirección que el cliente
//! probó controlar con la clave de `JoinedChannel`. La tarea de envío manda
//! los `Request` (cada `BIND_RETRY_INTERVAL` hasta el primer `Ack`, después
//! cada `REBIND_INTERVAL`); la de recepción contesta los retos y reconoce el
//! `Ack`. Comparten solo un `AtomicBool` (`bound`). El reenlace periódico
//! también mantiene abierto el mapeo del NAT, así que ya no hay paquetes de
//! silencio de arranque ni keepalive.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use entropy_protocol::e2e::{E2eChannel, E2eError};
use entropy_protocol::types::{ChannelId, UserId};
use entropy_protocol::voice::{VoiceFlags, VoiceHeader, VoicePacket, VoicePacketError};
use entropy_protocol::voice_bind::{is_bind_datagram, BindClient, ClientStep, BIND_RETRY_INTERVAL, REBIND_INTERVAL};
use ringbuf::traits::{Consumer, Observer, Producer};
use tokio::sync::mpsc;

use crate::voice::codec::{VoiceDecoder, FRAME_SAMPLES};
use crate::voice::mixer::mix_frames;

/// Sin `Ack` durante este tiempo, se avisa una vez en el log: la voz no
/// funciona y no hay otra señal (no hay UI para esto).
pub const BIND_WARN_AFTER: Duration = Duration::from_secs(5);

/// Tiempos del enlace UDP. Los de producción vienen de `entropy_protocol`;
/// las pruebas inyectan otros más cortos.
#[derive(Debug, Clone, Copy)]
pub struct BindTiming {
    /// Cada cuánto se repite el `Request` mientras no llegó el primer `Ack`.
    pub retry: Duration,
    /// Cada cuánto se reenlaza una vez enlazado (cambios de NAT).
    pub rebind: Duration,
    /// Cuándo avisar que el enlace no se completa.
    pub warn_after: Duration,
}

impl Default for BindTiming {
    fn default() -> Self {
        Self { retry: BIND_RETRY_INTERVAL, rebind: REBIND_INTERVAL, warn_after: BIND_WARN_AFTER }
    }
}

/// Decide cuándo avisar que el enlace no se completó: una sola vez, pasado
/// `after` desde `started`, y nunca si ya está enlazado. Tiempo inyectado.
pub struct BindWarning {
    started: Instant,
    after: Duration,
    warned: bool,
}

impl BindWarning {
    pub fn new(started: Instant, after: Duration) -> Self {
        Self { started, after, warned: false }
    }

    /// `true` exactamente una vez: la primera llamada sin enlace pasado el umbral.
    pub fn due(&mut self, now: Instant, bound: bool) -> bool {
        if bound || self.warned || now.saturating_duration_since(self.started) < self.after {
            return false;
        }
        self.warned = true;
        true
    }
}

/// Serializa un paquete de voz al framing de wire canónico. Delega
/// completamente en `VoicePacket::to_bytes` — nunca reimplementa el layout
/// a mano (design.md D6).
pub fn pack(header: &VoiceHeader, payload: &[u8]) -> Vec<u8> {
    VoicePacket::new(header.clone(), payload.to_vec()).to_bytes()
}

/// Deserializa un paquete de voz desde bytes UDP crudos. Delega completamente
/// en `VoicePacket::from_bytes` — nunca parsea campos individuales a mano
/// (design.md D6).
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
/// silencios (otros clientes pueden mandarlos), audio en claro (rechazado por
/// política), repetidos (la ventana anti-repetición de `E2eChannel::open`) y
/// los que no se pueden descifrar (sin clave del emisor o alterados).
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
    let mut guard = e2e.lock().unwrap();
    let Some(channel) = guard.as_mut() else {
        return Incoming::Dropped("sin estado E2E");
    };
    match channel.open(&header, &payload) {
        Ok(opus) => Incoming::Frame { sender: header.sender_id, opus },
        Err(E2eError::Replayed) => Incoming::Dropped("repetido"),
        Err(_) => Incoming::Dropped("no se pudo descifrar"),
    }
}

/// Qué es un datagrama recibido del nodo.
#[derive(Debug, PartialEq)]
pub enum Routed {
    /// Datagrama de enlace (`EVB1`), ya procesado por el `BindClient`.
    Bind(ClientStep),
    /// Paquete de voz, ya validado y descifrado (o descartado).
    Voice(Incoming),
}

/// Clasifica un datagrama: los de enlace van siempre al `BindClient`, sean
/// válidos o no, y nunca al camino de voz. `e2e` es `None` si la sesión no
/// tiene audio (pruebas de red).
pub fn route_datagram(
    bind: &mut BindClient,
    e2e: Option<&StdMutex<Option<E2eChannel>>>,
    buf: &[u8],
    self_id: UserId,
) -> Routed {
    if is_bind_datagram(buf) {
        return Routed::Bind(bind.handle(buf));
    }
    match e2e {
        Some(e2e) => Routed::Voice(open_packet(e2e, buf, self_id)),
        None => Routed::Voice(Incoming::Dropped("sin audio")),
    }
}

/// Tarea de envío (design.md D6). Primero, y antes que cualquier otra cosa, el
/// `Request` de enlace; después `select!` sobre:
/// - el enlace: repite el `Request` cada `timing.retry` hasta el primer `Ack`
///   (la tarea de recepción pone `bound`) y cada `timing.rebind` después. Sigue
///   aunque el micrófono esté muteado: el reenlace es lo que mantiene la dirección
///   (y el NAT) vigente. Sin `Ack` pasado `timing.warn_after`, avisa una vez.
/// - el micrófono (cada 5 ms): Opus → cifrado → UDP. Antes del primer `Ack`, y
///   muteado, el audio capturado se descarta: no se encola para mandarlo después.
///   Un reenlace en curso no corta la voz (`bound` nunca vuelve a `false`).
/// - el apagado.
#[allow(clippy::too_many_arguments)]
pub async fn run_send_task(
    socket: Arc<tokio::net::UdpSocket>,
    channel_id: ChannelId,
    self_id: UserId,
    bind_request: Vec<u8>,
    bound: Arc<AtomicBool>,
    timing: BindTiming,
    mut shutdown_rx: mpsc::Receiver<()>,
    mut audio: Option<SendAudio>,
) {
    let mut drain_interval = tokio::time::interval(Duration::from_millis(5));
    let mut warning = BindWarning::new(Instant::now(), timing.warn_after);
    // Ya visto `bound` aquí: desde entonces el enlace se repite cada `rebind`.
    let mut bound_seen = false;
    let next_bind = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(next_bind);

    let mut sequence: u32 = 0;

    loop {
        tokio::select! {
            biased;
            _ = shutdown_rx.recv() => {
                tracing::debug!("voice send task received shutdown signal, stopping");
                break;
            }
            _ = &mut next_bind => {
                if let Err(e) = socket.send(&bind_request).await {
                    tracing::warn!(error = %e, "no se pudo enviar el pedido de enlace UDP");
                }
                let is_bound = bound.load(Ordering::Acquire);
                if warning.due(Instant::now(), is_bound) {
                    tracing::warn!(
                        after_secs = timing.warn_after.as_secs(),
                        "el nodo no confirmó el enlace UDP: la voz no funciona hasta que lo haga"
                    );
                }
                let wait = if is_bound { timing.rebind } else { timing.retry };
                next_bind.as_mut().reset(tokio::time::Instant::now() + wait);
            }
            _ = drain_interval.tick() => {
                let is_bound = bound.load(Ordering::Acquire);
                if is_bound && !bound_seen {
                    bound_seen = true;
                    next_bind.as_mut().reset(tokio::time::Instant::now() + timing.rebind);
                }
                // Micrófono → Opus → cifrado → UDP, un frame de 20 ms a la vez.
                let Some(a) = audio.as_mut() else { continue };
                while a.capture.occupied_len() >= FRAME_SAMPLES {
                    let mut pcm = [0.0f32; FRAME_SAMPLES];
                    a.capture.pop_slice(&mut pcm);
                    if !is_bound || a.mic_muted.load(Ordering::Relaxed) {
                        continue; // sin enlace o muteado: se descarta, no se envía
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
                }
            }
        }
    }
}

/// Tarea de recepción: los datagramas de enlace van al `BindClient` (contesta
/// retos y, con el `Ack`, pone `bound`); la voz va UDP → descifrado → Opus →
/// cola por emisor, y cada 20 ms se mezcla un frame de cada emisor y se entrega
/// a los parlantes.
pub async fn run_recv_task(
    socket: Arc<tokio::net::UdpSocket>,
    self_id: entropy_protocol::types::UserId,
    mut bind: BindClient,
    bound: Arc<AtomicBool>,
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
                let e2e = audio.as_ref().map(|a| a.e2e.as_ref());
                let (sender, opus) = match route_datagram(&mut bind, e2e, &buf[..n], self_id) {
                    Routed::Bind(ClientStep::Send(response)) => {
                        if let Err(e) = socket.send(&response).await {
                            tracing::warn!(error = %e, "no se pudo contestar el reto de enlace UDP");
                        }
                        continue;
                    }
                    Routed::Bind(ClientStep::Bound) => {
                        if !bound.swap(true, Ordering::AcqRel) {
                            tracing::info!("dirección UDP de voz enlazada con el nodo");
                        }
                        continue;
                    }
                    Routed::Bind(ClientStep::Ignored) => {
                        tracing::trace!("datagrama de enlace inválido descartado");
                        continue;
                    }
                    Routed::Voice(Incoming::Frame { sender, opus }) => (sender, opus),
                    Routed::Voice(Incoming::Dropped(reason)) => {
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

    /// Silence-flag framing: a silence packet round-trips with an empty
    /// payload and `flags.is_silence() == true`. This client no longer sends
    /// them (the UDP bind replaced the bootstrap/keepalive), but receivers
    /// still recognise and drop them (`open_packet`).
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
    // S7: authenticated UDP bind. Real loopback UDP; the fake node answers
    // with the protocol's own `BindServer`. Short injected intervals keep
    // the tests fast and independent of the real 500 ms / 5 s timings.
    // -----------------------------------------------------------------

    use entropy_protocol::voice_bind::{BindDatagram, BindServer, VoiceBindKey, BIND_MAGIC};
    use ringbuf::traits::Split;
    use ringbuf::HeapRb;
    use tokio::net::UdpSocket;

    const TIMING: BindTiming = BindTiming {
        retry: Duration::from_millis(30),
        rebind: Duration::from_millis(150),
        warn_after: Duration::from_secs(5),
    };

    /// What the fake node received.
    #[derive(Debug, PartialEq)]
    enum Got {
        Request([u8; 32]),
        Response([u8; 32]),
        Voice,
        Other,
    }

    struct Node {
        socket: UdpSocket,
        server: BindServer,
        client: Option<std::net::SocketAddr>,
        /// Every voice packet received, in order.
        voice: Vec<Vec<u8>>,
    }

    impl Node {
        async fn next(&mut self, millis: u64) -> Option<Got> {
            let mut buf = [0u8; 2048];
            let (n, from) = tokio::time::timeout(Duration::from_millis(millis), self.socket.recv_from(&mut buf))
                .await
                .ok()?
                .ok()?;
            self.client = Some(from);
            let data = &buf[..n];
            Some(match BindDatagram::parse(data) {
                Ok(BindDatagram::Request { tag, .. }) => Got::Request(tag),
                Ok(BindDatagram::Response { tag, .. }) => Got::Response(tag),
                Ok(_) => Got::Other,
                Err(_) if unpack(data).is_ok() => {
                    self.voice.push(data.to_vec());
                    Got::Voice
                }
                Err(_) => Got::Other,
            })
        }

        /// Everything received during `millis`.
        async fn collect(&mut self, millis: u64) -> Vec<Got> {
            let deadline = Instant::now() + Duration::from_millis(millis);
            let mut out = Vec::new();
            while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                match self.next(left.as_millis() as u64 + 1).await {
                    Some(got) => out.push(got),
                    None => break,
                }
            }
            out
        }

        /// Next bind request (voice and other datagrams are recorded and skipped).
        async fn request(&mut self) -> [u8; 32] {
            loop {
                match self.next(2000).await {
                    Some(Got::Request(tag)) => return tag,
                    Some(_) => continue,
                    None => panic!("no bind request arrived"),
                }
            }
        }

        async fn response(&mut self) -> [u8; 32] {
            loop {
                match self.next(2000).await {
                    Some(Got::Response(tag)) => return tag,
                    Some(_) => continue,
                    None => panic!("no bind response arrived"),
                }
            }
        }

        async fn send(&self, data: &[u8]) {
            self.socket.send_to(data, self.client.expect("client address")).await.unwrap();
        }

        /// Answers a request with a real challenge.
        async fn challenge(&mut self, tag: [u8; 32]) {
            let challenge = self
                .server
                .on_request(&tag, self.client.unwrap(), Instant::now())
                .expect("the client's request is valid");
            self.send(&challenge).await;
        }

        /// Completes the challenge-response but returns the Ack instead of sending it.
        async fn ack_for(&mut self, tag: [u8; 32]) -> Vec<u8> {
            self.challenge(tag).await;
            let response = self.response().await;
            self.server
                .on_response(&response, self.client.unwrap(), Instant::now())
                .expect("the client's response is valid")
        }

        async fn answer(&mut self, tag: [u8; 32]) {
            let ack = self.ack_for(tag).await;
            self.send(&ack).await;
        }

        async fn bind(&mut self, client: &Client) {
            let tag = self.request().await;
            self.answer(tag).await;
            client.is_bound().await;
        }

        /// Waits up to 5 s for `count` voice packets, then `extra_millis` more to catch
        /// any that should not be there. Returns how many arrived.
        async fn voice_expecting(&mut self, count: usize, extra_millis: u64) -> usize {
            let before = self.voice.len();
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.voice.len() - before < count && Instant::now() < deadline {
                self.next(100).await;
            }
            self.collect(extra_millis).await;
            self.voice.len() - before
        }

        /// Voice packets received during `millis`.
        async fn voice_within(&mut self, millis: u64) -> usize {
            let before = self.voice.len();
            self.collect(millis).await;
            self.voice.len() - before
        }
    }

    struct Client {
        me: UserId,
        expected_request: [u8; 32],
        mic: ringbuf::HeapProd<f32>,
        muted: Arc<AtomicBool>,
        bound: Arc<AtomicBool>,
        peer_id: UserId,
        peer: StdMutex<Option<E2eChannel>>,
        /// Dropping them stops both tasks.
        _stops: (mpsc::Sender<()>, mpsc::Sender<()>),
    }

    impl Client {
        /// Pushes `frames` 20 ms frames of a tone into the capture ring.
        fn speak(&mut self, frames: usize) {
            let tone: Vec<f32> = (0..FRAME_SAMPLES * frames).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
            assert_eq!(self.mic.push_slice(&tone), tone.len());
        }

        /// Waits until the client processed the Ack. Audio captured before that is
        /// discarded on purpose, so a test that speaks earlier would race with it.
        async fn is_bound(&self) {
            for _ in 0..400 {
                if self.bound.load(Ordering::Acquire) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("the client never processed the Ack");
        }

        /// Waits until the send task took everything out of the capture ring.
        async fn drained(&self) {
            for _ in 0..200 {
                if self.mic.occupied_len() == 0 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("the send task never drained the capture ring");
        }
    }

    fn tag_of(request: &[u8]) -> [u8; 32] {
        match BindDatagram::parse(request) {
            Ok(BindDatagram::Request { tag, .. }) => tag,
            other => panic!("not a request: {other:?}"),
        }
    }

    /// A client (send + recv task, with audio and E2E) and its fake node.
    async fn start() -> (Node, Client) {
        let (a_id, a, b_id, b, channel) = paired_channels();
        let key = VoiceBindKey::generate();
        let node_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        socket.connect(node_socket.local_addr().unwrap()).await.unwrap();
        let socket = Arc::new(socket);

        let (mic, capture) = HeapRb::<f32>::new(10 * FRAME_SAMPLES).split();
        let muted = Arc::new(AtomicBool::new(false));
        let bind = BindClient::new(key.clone(), channel, a_id);
        let expected_request = tag_of(&bind.request());
        let bound = Arc::new(AtomicBool::new(false));
        let (send_stop, send_rx) = mpsc::channel(1);
        let (recv_stop, recv_rx) = mpsc::channel(1);
        let encoder = crate::voice::codec::VoiceEncoder::new(
            crate::voice::codec::MAX_ENCODED_BYTES - entropy_protocol::e2e::VOICE_E2E_OVERHEAD,
        )
        .unwrap();
        tokio::spawn(run_send_task(
            Arc::clone(&socket),
            channel,
            a_id,
            bind.request(),
            Arc::clone(&bound),
            TIMING,
            send_rx,
            Some(SendAudio { capture, encoder, e2e: Arc::new(a), mic_muted: Arc::clone(&muted) }),
        ));
        tokio::spawn(run_recv_task(socket, a_id, bind, Arc::clone(&bound), recv_rx, None));

        let node = Node { socket: node_socket, server: BindServer::new(key, channel, a_id), client: None, voice: Vec::new() };
        let client = Client {
            me: a_id,
            expected_request,
            mic,
            muted,
            bound,
            peer_id: b_id,
            peer: b,
            _stops: (send_stop, recv_stop),
        };
        (node, client)
    }

    /// S7: the first datagram is a bind request, and before the Ack only
    /// (identical) requests leave, even while the microphone has audio.
    #[tokio::test]
    async fn the_first_datagram_is_a_bind_request_and_nothing_else_leaves_before_the_ack() {
        let (mut node, mut client) = start().await;
        client.speak(3);

        let got = node.collect(300).await;
        assert!(got.len() >= 3, "it retries while unbound: {got:?}");
        for g in &got {
            assert_eq!(g, &Got::Request(client.expected_request), "only bind requests before the Ack: {got:?}");
        }
        assert!(node.voice.is_empty());
    }

    #[tokio::test]
    async fn it_retries_when_the_request_is_lost() {
        let (mut node, mut client) = start().await;
        let _lost = node.request().await;
        let retry = node.request().await;
        node.answer(retry).await;
        client.is_bound().await;

        client.speak(1);
        assert_eq!(node.voice_expecting(1, 50).await, 1, "bound after answering the retry");
    }

    #[tokio::test]
    async fn it_retries_when_the_ack_is_lost() {
        let (mut node, mut client) = start().await;
        let tag = node.request().await;
        let _lost_ack = node.ack_for(tag).await;

        let retry = node.request().await;
        assert!(node.voice.is_empty(), "no voice without an Ack");
        node.answer(retry).await;
        client.is_bound().await;

        client.speak(1);
        assert_eq!(node.voice_expecting(1, 50).await, 1, "bound after the second Ack");
    }

    #[tokio::test]
    async fn after_the_ack_encrypted_voice_flows() {
        let (mut node, mut client) = start().await;
        node.bind(&client).await;

        client.speak(2);
        assert_eq!(node.voice_expecting(2, 50).await, 2);
        for packet in &node.voice {
            match open_packet(&client.peer, packet, client.peer_id) {
                Incoming::Frame { sender, .. } => assert_eq!(sender, client.me),
                other => panic!("the peer must decrypt our voice: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn audio_captured_before_the_bind_is_discarded_not_sent_later() {
        let (mut node, mut client) = start().await;
        client.speak(5);
        client.drained().await;

        node.bind(&client).await;
        assert_eq!(node.voice_within(200).await, 0, "audio from before the bind is never sent");
        assert!(node.voice.is_empty());

        client.speak(1);
        assert_eq!(node.voice_expecting(1, 50).await, 1, "only audio captured after the bind");
    }

    #[tokio::test]
    async fn it_rebinds_periodically_and_voice_continues_meanwhile() {
        let (mut node, mut client) = start().await;
        node.bind(&client).await;

        // A rebind left in progress: challenged, answered, never acknowledged.
        let first = node.request().await;
        let started = Instant::now();
        let _ = node.ack_for(first).await;

        client.speak(2);
        assert_eq!(node.voice_expecting(2, 50).await, 2, "a rebind in progress does not interrupt voice");

        let _next = node.request().await;
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "once bound it repeats every rebind interval, not every retry interval"
        );
        client.speak(1);
        assert_eq!(node.voice_expecting(1, 50).await, 1);
    }

    #[tokio::test]
    async fn it_keeps_rebinding_while_muted() {
        let (mut node, mut client) = start().await;
        node.bind(&client).await;
        client.muted.store(true, Ordering::Relaxed);
        client.speak(3);

        let got = node.collect(400).await;
        let requests = got.iter().filter(|g| matches!(g, Got::Request(_))).count();
        assert!(requests >= 2, "muted, it still rebinds: {got:?}");
        assert!(node.voice.is_empty(), "muted: no voice");
    }

    #[tokio::test]
    async fn a_forged_challenge_or_ack_does_not_bind() {
        let (mut node, mut client) = start().await;

        let _ = node.request().await;
        node.send(&BindDatagram::Challenge { challenge: [7; 32], tag: [9; 32] }.to_bytes()).await;
        let got = node.collect(100).await;
        assert!(!got.iter().any(|g| matches!(g, Got::Response(_))), "a forged challenge is not answered: {got:?}");

        let tag = node.request().await;
        let _real_ack = node.ack_for(tag).await;
        node.send(&BindDatagram::Ack { tag: [0; 32] }.to_bytes()).await;

        client.speak(2);
        let got = node.collect(250).await;
        assert!(node.voice.is_empty(), "a forged Ack does not bind");
        let requests = got.iter().filter(|g| matches!(g, Got::Request(_))).count();
        assert!(requests >= 3, "still retrying at the unbound interval: {got:?}");
    }

    /// S7: bind datagrams go to the bind state machine, never to the voice
    /// path, whether valid or not; voice packets still reach it.
    #[test]
    fn bind_datagrams_are_never_treated_as_voice() {
        let (a_id, a, b_id, b, channel) = paired_channels();
        let key = VoiceBindKey::generate();
        let mut bind = BindClient::new(key.clone(), channel, b_id);
        let mut server = BindServer::new(key, channel, b_id);
        let addr = "127.0.0.1:9".parse().unwrap();

        let challenge = server.on_request(&tag_of(&bind.request()), addr, Instant::now()).unwrap();
        assert!(matches!(route_datagram(&mut bind, Some(&b), &challenge, b_id), Routed::Bind(ClientStep::Send(_))));

        let mut short = BIND_MAGIC.to_vec();
        short.push(9);
        for junk in [BIND_MAGIC.to_vec(), short, BindDatagram::Ack { tag: [0; 32] }.to_bytes(), bind.request()] {
            assert_eq!(route_datagram(&mut bind, Some(&b), &junk, b_id), Routed::Bind(ClientStep::Ignored));
            assert_eq!(route_datagram(&mut bind, None, &junk, b_id), Routed::Bind(ClientStep::Ignored));
        }

        let voice = seal_frame(&a, channel, a_id, 1, b"opus").unwrap();
        assert_eq!(
            route_datagram(&mut bind, Some(&b), &voice, b_id),
            Routed::Voice(Incoming::Frame { sender: a_id, opus: b"opus".to_vec() })
        );
    }

    /// S8 at the client: a duplicated voice packet is decrypted once.
    #[test]
    fn the_same_voice_packet_opens_only_once() {
        let (a_id, a, b_id, b, channel) = paired_channels();
        let packet = seal_frame(&a, channel, a_id, 1, b"opus").unwrap();
        assert_eq!(open_packet(&b, &packet, b_id), Incoming::Frame { sender: a_id, opus: b"opus".to_vec() });
        assert_eq!(open_packet(&b, &packet, b_id), Incoming::Dropped("repetido"));
    }

    /// S8 end to end in the receive task: received twice, played once.
    #[tokio::test]
    async fn the_same_voice_packet_received_twice_is_played_once() {
        let (a_id, a, b_id, b, channel) = paired_channels();
        let node = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        socket.connect(node.local_addr().unwrap()).await.unwrap();
        let client_addr = socket.local_addr().unwrap();
        let (playback, mut speakers) = HeapRb::<f32>::new(10 * FRAME_SAMPLES).split();
        let (_stop, stop_rx) = mpsc::channel(1);
        tokio::spawn(run_recv_task(
            Arc::new(socket),
            b_id,
            BindClient::new(VoiceBindKey::generate(), channel, b_id),
            Arc::new(AtomicBool::new(false)),
            stop_rx,
            Some(RecvAudio { playback, e2e: Arc::new(b), deafened: Arc::new(AtomicBool::new(false)) }),
        ));

        let mut encoder = crate::voice::codec::VoiceEncoder::new(200).unwrap();
        let tone: [f32; FRAME_SAMPLES] = std::array::from_fn(|i| (i as f32 * 0.05).sin() * 0.3);
        let opus = encoder.encode(&tone).unwrap().to_vec();
        let packet = seal_frame(&a, channel, a_id, 1, &opus).unwrap();
        node.send_to(&packet, client_addr).await.unwrap();
        node.send_to(&packet, client_addr).await.unwrap();

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(speakers.occupied_len(), FRAME_SAMPLES, "exactly one frame reaches the speakers");
        let mut played = vec![0.0f32; FRAME_SAMPLES];
        speakers.pop_slice(&mut played);
    }

    /// S7: without an Ack the user gets one warning after the threshold, and
    /// none once bound.
    #[test]
    fn the_missing_bind_warning_fires_once_after_the_threshold() {
        let t0 = Instant::now();
        let after = Duration::from_secs(5);
        let mut warning = BindWarning::new(t0, after);
        assert!(!warning.due(t0 + Duration::from_millis(4900), false));
        assert!(warning.due(t0 + after, false));
        assert!(!warning.due(t0 + Duration::from_secs(6), false), "only once");

        let mut bound = BindWarning::new(t0, after);
        assert!(!bound.due(t0 + Duration::from_secs(10), true), "no warning once bound");
        assert_eq!(BindTiming::default().warn_after, after);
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
        let nonce_of = |c: &E2eChannel, tok: &str| match KeyExchangePayload::decode(&c.identity_payload(tok)).unwrap() {
            KeyExchangePayload::Identity { nonce, .. } => nonce,
            other => panic!("expected Identity, got {other:?}"),
        };
        let (a_nonce, b_nonce) = (nonce_of(&a, &a_tok), nonce_of(&b, &b_tok));
        a.accept_peer_token(b_id, &b_tok, b_nonce, 1).unwrap();
        b.accept_peer_token(a_id, &a_tok, a_nonce, 1).unwrap();
        let KeyExchangePayload::SenderKey { wrapped } = a.wrapped_own_keys_for(b_id).unwrap().remove(0) else { panic!() };
        b.accept_sender_key(a_id, &wrapped).unwrap();
        let KeyExchangePayload::SenderKey { wrapped } = b.wrapped_own_keys_for(a_id).unwrap().remove(0) else { panic!() };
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
