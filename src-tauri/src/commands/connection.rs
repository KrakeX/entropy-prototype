use entropy_protocol::e2e::E2eChannel;
use entropy_protocol::messages::{ClientMessage, ErrorCode, HelloMessage, JoinedChannelMessage, ServerMessage};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State};
use tokio::sync::Mutex;
use crate::signaling::quic_client;
use crate::state::{AppState, NodeConnection, PendingJoin};

/// Payload de `voice://joined` para la interfaz web: `JoinedChannelMessage` sin
/// `voice_bind_key`, que nunca sale del backend (S7).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceJoinedEvent {
    pub channel_id: entropy_protocol::types::ChannelId,
    pub channel_type: entropy_protocol::types::ChannelType,
    pub existing_participants: Vec<entropy_protocol::types::UserInfo>,
}

impl From<&JoinedChannelMessage> for VoiceJoinedEvent {
    fn from(joined: &JoinedChannelMessage) -> Self {
        Self {
            channel_id: joined.channel_id,
            channel_type: joined.channel_type,
            existing_participants: joined.existing_participants.clone(),
        }
    }
}

/// Tauri event emitted on the frontend once `ServerMessage::JoinedChannel`
/// resolves the pending join for its channel (design.md D9); a late or
/// unrelated reply emits nothing. Its payload is a `VoiceJoinedEvent`: never
/// the bind key.
const EVENT_VOICE_JOINED: &str = "voice://joined";

/// Evento emitido cuando el nodo cierra la conexión actual (no al desconectar a pedido).
const EVENT_CONNECTION_CLOSED: &str = "connection://closed";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionInfo {
    pub node_id: String,
    pub ip: String,
    pub port_udp: u16,
    pub port_quic: u16,
    pub latency_ms: u32,
    pub encryption_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionStatus {
    pub connected: bool,
    pub node_id: Option<String>,
    pub latency_ms: Option<u32>,
    pub encryption_active: bool,
    pub competition_mode: bool,
}

/// Conecta el cliente a un nodo Entropy.
/// Establece sesión QUIC para señalización (Hello/Welcome handshake).
///
/// `app: tauri::AppHandle<R>` (design.md D9) is generic over the Tauri
/// `Runtime` — same pattern Tauri's own plugin commands use — so it is
/// callable both from the real app (registered via `generate_handler!`,
/// which monomorphizes `R` to the app's concrete runtime automatically) and
/// from tests against `tauri::test::mock_app()`'s `MockRuntime`, with no
/// webview required.
#[tauri::command]
pub async fn connect_to_node<R: tauri::Runtime>(
    state: State<'_, AppState>,
    app: tauri::AppHandle<R>,
    ip: String,
    port_udp: u16,
    port_quic: u16,
    tls_cert_sha256: Option<String>,
) -> Result<ConnectionInfo, String> {
    tracing::info!("Connecting to node {}  udp={} quic={}", ip, port_udp, port_quic);
    let _lifecycle = state.lifecycle.lock().await;

    let session = state
        .auth
        .read()
        .await
        .clone()
        .ok_or_else(|| "Inicia sesión antes de conectarte a un nodo".to_string())?;

    // Conectarse a otro nodo cierra antes la conexión y la voz actuales.
    if let Err(e) = teardown_connection(&state).await {
        tracing::warn!(error = %e, "error cerrando la conexión anterior");
    }

    // 1. Establecer conexión QUIC
    let connection = quic_client::connect(&ip, port_quic, tls_cert_sha256.as_deref())
        .await
        .map_err(|e| format!("No se pudo conectar al nodo: {e}"))?;

    match handshake(&connection, &session).await {
        Ok((send, recv, welcome)) => {
            Ok(finish_connect(&state, app, connection, send, recv, welcome, &session, ip, port_udp, port_quic).await)
        }
        Err(e) => {
            // Un handshake fallido no deja una conexión a medio abrir.
            connection.close(0u32.into(), b"handshake_failed");
            Err(e)
        }
    }
}

/// Abre el stream de señalización, envía Hello y espera Welcome.
async fn handshake(
    connection: &quinn::Connection,
    session: &crate::commands::auth::AuthSession,
) -> Result<(quinn::SendStream, quinn::RecvStream, entropy_protocol::messages::WelcomeMessage), String> {
    // 2. Abrir stream bidireccional de señalización
    let (mut send, mut recv) = connection
        .open_bi()
        .await
        .map_err(|e| format!("Error abriendo stream de señalización: {e}"))?;

    // 3. Enviar Hello con la identidad de la sesión (token firmado por el BFF).
    let user_id = session.user_id;
    let hello = ClientMessage::Hello(HelloMessage {
        user_id,
        protocol_version: entropy_protocol::constants::PROTOCOL_VERSION,
        session_token: session.session_token.clone(),
    });

    quic_client::send_framed(&mut send, &hello)
        .await
        .map_err(|e| format!("Error enviando Hello: {e}"))?;

    tracing::debug!(user_id = %user_id, "Hello enviado al nodo");

    // 4. Leer Welcome del servidor
    let bytes = quic_client::recv_framed(&mut recv)
        .await
        .map_err(|e| format!("Error recibiendo Welcome: {e}"))?;

    let server_msg: ServerMessage = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Error parseando respuesta del nodo: {e}"))?;

    let welcome = match server_msg {
        ServerMessage::Welcome(w) => w,
        ServerMessage::Error(e) if e.code == ErrorCode::InvalidSessionToken => {
            return Err("Tu sesión no es válida o expiró: vuelve a iniciar sesión".to_string());
        }
        ServerMessage::Error(e) => {
            return Err(format!("Nodo rechazó la conexión: {:?} — {}", e.code, e.message));
        }
        other => {
            return Err(format!("Respuesta inesperada del nodo: {other:?}"));
        }
    };
    Ok((send, recv, welcome))
}

/// Guarda la conexión ya establecida y arranca su loop de recepción.
#[allow(clippy::too_many_arguments)]
async fn finish_connect<R: tauri::Runtime>(
    state: &AppState,
    app: tauri::AppHandle<R>,
    connection: quinn::Connection,
    send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    welcome: entropy_protocol::messages::WelcomeMessage,
    session: &crate::commands::auth::AuthSession,
    ip: String,
    port_udp: u16,
    port_quic: u16,
) -> ConnectionInfo {
    let my_identity_token = session.identity_token.clone();

    // Persistir el user_id EXACTO enviado en Hello: el enlace UDP de voz
    // (`voice_bind`) y la exclusión del emisor propio en el SFU van keyed por
    // este id, así que una VoiceSession que generara uno nuevo no podría
    // enlazar su dirección y rompería la self-echo exclusion.
    *state.self_user_id.write().await = Some(session.user_id);

    let node_id = welcome.node_id.to_string();
    tracing::info!(
        node_id = %node_id,
        session_id = %welcome.session_id,
        "Welcome recibido — sesión establecida"
    );

    // 5. Guardar metadatos de la conexión en el estado global
    *state.current_connection.write().await = Some(NodeConnection {
        node_id: node_id.clone(),
        ip: ip.clone(),
        port_udp,
        port_quic,
    });

    // 6. Guardar conexión y stream de envío para comandos futuros (join_voice_channel, etc.)
    *state.quic_connection.lock().await = Some(connection.clone());
    *state.quic_send.lock().await = Some(send);

    // 7. Spawn tarea de background para recibir mensajes del servidor
    // (design.md D9): la ÚNICA tarea lectora/dispatcher de este stream QUIC
    // — nunca se crea una segunda. `pending_join`/`voice_session` (ambos
    // `Arc`s) se clonan aquí para que el join command pueda correlacionar
    // su `JoinedChannel` sin que este loop necesite un segundo lector.
    let pending_join = state.pending_join.clone();
    let stable_id = connection.stable_id();
    // Estado E2E y stream de envío: el loop responde el intercambio de claves.
    let e2e = state.e2e.clone();
    let quic_send = state.quic_send.clone();
    tokio::spawn(async move {
        tracing::debug!("Iniciando loop de recepción de mensajes del nodo");
        loop {
            match quic_client::recv_framed(&mut recv).await {
                Ok(bytes) => match serde_json::from_slice::<ServerMessage>(&bytes) {
                    Ok(server_msg) => {
                        let dispatched = dispatch_server_message(server_msg, &pending_join, &e2e, &my_identity_token).await;
                        if let Some(joined) = dispatched.joined {
                            if let Err(e) = app.emit(EVENT_VOICE_JOINED, VoiceJoinedEvent::from(&joined)) {
                                tracing::warn!(error = %e, "failed to emit voice://joined event");
                            }
                        }
                        if let Err(e) = send_all(&quic_send, &dispatched.outgoing).await {
                            tracing::warn!(error = %e, "no se pudo responder el intercambio de claves");
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "mensaje del nodo malformado"),
                },
                Err(e) => {
                    tracing::info!(error = %e, "conexión con el nodo cerrada");
                    break;
                }
            }
        }
        on_connection_lost(&app, stable_id).await;
    });

    ConnectionInfo {
        node_id,
        ip,
        port_udp,
        port_quic,
        latency_ms: 0,
        encryption_status: "authenticated".to_string(),
    }
}

/// El loop de recepción terminó: si su conexión sigue siendo la actual, limpia
/// todo y avisa `connection://closed`. Si fue reemplazada o cerrada a pedido,
/// no toca nada.
async fn on_connection_lost<R: tauri::Runtime>(app: &tauri::AppHandle<R>, stable_id: usize) {
    let state = app.state::<AppState>();
    // Primero, sin el lock del ciclo de vida, hacer fallar al join que espera
    // respuesta: así suelta el lock pronto y no hay deadlock. Con el lock de la
    // conexión tomado, para no tocar el join de una conexión nueva.
    {
        let current = state.quic_connection.lock().await;
        if current.as_ref().map(quinn::Connection::stable_id) != Some(stable_id) {
            return;
        }
        drop(state.pending_join.lock().await.take());
    }

    let _lifecycle = state.lifecycle.lock().await;
    let still_current =
        state.quic_connection.lock().await.as_ref().map(quinn::Connection::stable_id) == Some(stable_id);
    if !still_current {
        return;
    }
    if let Err(e) = teardown_connection(&state).await {
        tracing::warn!(error = %e, "error limpiando la conexión cerrada por el nodo");
    }
    if let Err(e) = app.emit(EVENT_CONNECTION_CLOSED, ()) {
        tracing::warn!(error = %e, "failed to emit connection://closed event");
    }
}

/// Cierre único de la conexión, usado por connect, disconnect, logout y el loop
/// de recepción. El llamador ya tiene `state.lifecycle`. Detiene la voz y borra
/// todo el estado de voz y de conexión; devuelve el error de la voz si lo hubo.
pub(crate) async fn teardown_connection(state: &AppState) -> Result<(), String> {
    let voice = crate::commands::channels::teardown_voice(state, true).await;

    if let Some(mut send) = state.quic_send.lock().await.take() {
        let _ = send.finish();
    }
    // El loop de recepción de esta conexión termina solo y, como ya no es la
    // actual, no vuelve a limpiar.
    if let Some(conn) = state.quic_connection.lock().await.take() {
        conn.close(0u32.into(), b"client_disconnect");
    }
    *state.current_connection.write().await = None;
    *state.self_user_id.write().await = None;
    *state.pending_join.lock().await = None;
    voice
}

/// Desconecta del nodo actual, libera recursos de voz y cierra la sesión QUIC.
#[tauri::command]
pub async fn disconnect(state: State<'_, AppState>) -> Result<(), String> {
    tracing::info!("Disconnecting from current node");
    let _lifecycle = state.lifecycle.lock().await;
    let result = teardown_connection(&state).await;
    tracing::info!("Desconectado del nodo");
    result
}

/// Devuelve el estado actual de la conexión al frontend.
#[tauri::command]
pub async fn get_connection_status(
    state: State<'_, AppState>,
) -> Result<ConnectionStatus, String> {
    use std::sync::atomic::Ordering;
    let connection = state.current_connection.read().await;
    Ok(ConnectionStatus {
        connected: connection.is_some(),
        node_id: connection.as_ref().map(|c| c.node_id.clone()),
        latency_ms: None,
        encryption_active: connection.is_some(),
        competition_mode: state.competition_mode.load(Ordering::Relaxed),
    })
}

/// Resultado de despachar un mensaje del nodo.
#[derive(Debug, Default)]
pub(crate) struct Dispatched {
    /// `Some` solo si un `JoinedChannel` resolvió el join pendiente (para emitir
    /// `voice://joined`).
    pub joined: Option<JoinedChannelMessage>,
    /// Mensajes que hay que enviar al nodo como respuesta (intercambio de claves).
    pub outgoing: Vec<ClientMessage>,
}

/// Escribe varios mensajes en el stream de señalización.
pub(crate) async fn send_all(
    quic_send: &Mutex<Option<quinn::SendStream>>,
    msgs: &[ClientMessage],
) -> anyhow::Result<()> {
    if msgs.is_empty() {
        return Ok(());
    }
    let mut guard = quic_send.lock().await;
    let send = guard
        .as_mut()
        .ok_or_else(|| anyhow::anyhow!("no hay stream de señalización activo"))?;
    for msg in msgs {
        quic_client::send_framed(send, msg).await?;
    }
    Ok(())
}

/// Task 3.5 [Req: JoinedChannel Dispatch In The Existing Recv Loop], extendido con
/// el intercambio de claves E2E:
/// - `JoinedChannel`: si es del canal del join pendiente, lo resuelve y se devuelve
///   en `joined`. Sin join pendiente, o de otro canal, se ignora (`joined: None`).
/// - `KeyExchangeRelay`: se procesa con el estado E2E del canal activo y las
///   respuestas (Answer / SenderKey) se devuelven en `outgoing`.
/// - `UserLeft`: se rota la clave propia y se reparte a los que quedan.
/// - Cualquier otro: solo `debug!`.
///
/// No toca `tauri::AppHandle` ni la red: el llamador emite el evento y escribe
/// `outgoing`, así esta función se prueba sin red.
pub(crate) async fn dispatch_server_message(
    msg: ServerMessage,
    pending_join: &Mutex<Option<PendingJoin>>,
    e2e: &std::sync::Mutex<Option<E2eChannel>>,
    my_identity_token: &str,
) -> Dispatched {
    match msg {
        ServerMessage::JoinedChannel(joined) => {
            // Solo cuenta la respuesta que espera el join en curso, y solo para SU canal:
            // una tardía (tras un timeout, un join fallido o una salida) no se informa,
            // y la de otro canal no resuelve el join pendiente.
            let mut pending = pending_join.lock().await;
            match pending.take() {
                Some(waiting) if waiting.channel_id == joined.channel_id => {
                    if waiting.reply.send(joined.clone()).is_ok() {
                        return Dispatched { joined: Some(joined), outgoing: Vec::new() };
                    }
                    tracing::warn!(channel_id = %joined.channel_id, "JoinedChannel llegó después de que el join se rindió");
                }
                Some(waiting) => {
                    tracing::warn!(
                        channel_id = %joined.channel_id,
                        pending = %waiting.channel_id,
                        "JoinedChannel de otro canal: se ignora y el join pendiente sigue esperando"
                    );
                    *pending = Some(waiting);
                }
                None => {
                    tracing::warn!(channel_id = %joined.channel_id, "JoinedChannel recibido sin un join pendiente esperando");
                }
            }
            Dispatched::default()
        }
        ServerMessage::KeyExchangeRelay(kex) => {
            let mut guard = e2e.lock().unwrap();
            let Some(channel) = guard.as_mut() else {
                tracing::debug!("intercambio de claves fuera de un canal: ignorado");
                return Dispatched::default();
            };
            let channel_id = channel.channel_id();
            let now = chrono::Utc::now().timestamp();
            match crate::crypto::e2e_client::on_key_exchange(channel, channel_id, my_identity_token, &kex, now) {
                Ok(outgoing) => Dispatched { joined: None, outgoing },
                Err(e) => {
                    tracing::warn!(error = %e, "intercambio de claves rechazado");
                    Dispatched::default()
                }
            }
        }
        ServerMessage::UserLeft { channel_id, user_id } => {
            let mut guard = e2e.lock().unwrap();
            match guard.as_mut() {
                Some(channel) if channel.channel_id() == channel_id => Dispatched {
                    joined: None,
                    outgoing: crate::crypto::e2e_client::on_user_left(channel, channel_id, user_id),
                },
                _ => Dispatched::default(),
            }
        }
        other => {
            tracing::debug!(?other, "mensaje recibido del nodo");
            Dispatched::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;
    use entropy_protocol::messages::WelcomeMessage;
    use entropy_protocol::types::{ChannelId, ChannelType, NodeId, SessionId};
    use std::time::Duration;
    use tauri::{Listener, Manager};

    // -----------------------------------------------------------------
    // Task 3.5 [Req: JoinedChannel Dispatch — both scenarios]. Unit tests
    // for `dispatch_server_message`, no network/AppHandle needed.
    // -----------------------------------------------------------------

    fn sample_joined(channel_id: ChannelId) -> JoinedChannelMessage {
        JoinedChannelMessage {
            channel_id,
            channel_type: ChannelType::Voice,
            existing_participants: vec![],
            voice_bind_key: entropy_protocol::voice_bind::VoiceBindKey::generate(),
        }
    }

    #[tokio::test]
    async fn joined_channel_resolves_the_pending_sender() {
        let (tx, rx) = oneshot::channel();
        let channel_id = ChannelId::new();
        let pending = Mutex::new(Some(PendingJoin { channel_id, reply: tx }));
        let no_e2e = std::sync::Mutex::new(None);
        let result = dispatch_server_message(
            ServerMessage::JoinedChannel(sample_joined(channel_id)),
            &pending,
            &no_e2e,
            "",
        )
        .await
        .joined;

        assert!(result.is_some(), "dispatch must return the JoinedChannel payload");
        assert_eq!(result.unwrap().channel_id, channel_id);

        let received = tokio::time::timeout(Duration::from_secs(1), rx)
            .await
            .expect("must not hang")
            .expect("oneshot must resolve");
        assert_eq!(received.channel_id, channel_id, "the pending waiter must receive the same message");

        assert!(
            pending.lock().await.is_none(),
            "the sender must be taken (consumed), never left behind for a second resolution"
        );
    }

    /// T9/A1: a `JoinedChannel` nobody is waiting for (after a timeout, a
    /// failed join or a leave) is not reported, so `voice://joined` is not
    /// emitted. It must not panic either.
    #[tokio::test]
    async fn a_joined_channel_with_no_pending_join_is_not_reported() {
        let pending: Mutex<Option<PendingJoin>> = Mutex::new(None);
        let no_e2e = std::sync::Mutex::new(None);
        let dispatched = dispatch_server_message(
            ServerMessage::JoinedChannel(sample_joined(ChannelId::new())),
            &pending,
            &no_e2e,
            "",
        )
        .await;

        assert!(dispatched.joined.is_none(), "a late JoinedChannel must not emit voice://joined");
        assert!(dispatched.outgoing.is_empty());
        assert!(pending.lock().await.is_none());
    }

    /// T9/A1: a late reply for channel X does not resolve the join pending for Y.
    #[tokio::test]
    async fn a_joined_channel_for_another_channel_does_not_resolve_the_pending_join() {
        let (tx, mut rx) = oneshot::channel();
        let (x, y) = (ChannelId::new(), ChannelId::new());
        let pending = Mutex::new(Some(PendingJoin { channel_id: y, reply: tx }));
        let no_e2e = std::sync::Mutex::new(None);

        let dispatched =
            dispatch_server_message(ServerMessage::JoinedChannel(sample_joined(x)), &pending, &no_e2e, "").await;

        assert!(dispatched.joined.is_none(), "the reply for X must not be reported");
        assert!(rx.try_recv().is_err(), "Y's join must not receive X's reply");
        assert_eq!(pending.lock().await.as_ref().map(|p| p.channel_id), Some(y), "Y's join keeps waiting");

        let dispatched =
            dispatch_server_message(ServerMessage::JoinedChannel(sample_joined(y)), &pending, &no_e2e, "").await;
        assert_eq!(dispatched.joined.map(|j| j.channel_id), Some(y));
        assert_eq!(rx.try_recv().map(|j| j.channel_id).ok(), Some(y), "Y's own reply resolves it");
    }

    /// T9/A1: a join that already gave up (its receiver is gone) is not reported.
    #[tokio::test]
    async fn a_joined_channel_for_a_join_that_gave_up_is_not_reported() {
        let (tx, rx) = oneshot::channel();
        let channel_id = ChannelId::new();
        let pending = Mutex::new(Some(PendingJoin { channel_id, reply: tx }));
        drop(rx);
        let no_e2e = std::sync::Mutex::new(None);

        let dispatched =
            dispatch_server_message(ServerMessage::JoinedChannel(sample_joined(channel_id)), &pending, &no_e2e, "")
                .await;

        assert!(dispatched.joined.is_none());
        assert!(pending.lock().await.is_none());
    }

    /// Other variants keep the pre-existing `debug!`-only behavior: no
    /// resolution attempt, no panic, `None` returned (no event emitted).
    #[tokio::test]
    async fn non_joined_channel_variant_is_a_no_op() {
        let (tx, rx) = oneshot::channel::<JoinedChannelMessage>();
        let pending = Mutex::new(Some(PendingJoin { channel_id: ChannelId::new(), reply: tx }));

        let no_e2e = std::sync::Mutex::new(None);
        let result = dispatch_server_message(
            ServerMessage::Pong { echo_timestamp_ms: 1, server_timestamp_ms: 2 },
            &pending,
            &no_e2e,
            "",
        )
        .await;

        assert!(result.joined.is_none(), "a non-JoinedChannel variant must not produce an emit payload");
        assert!(result.outgoing.is_empty());
        assert!(
            pending.lock().await.is_some(),
            "the pending sender must be left untouched by an unrelated variant"
        );
        drop(rx); // silence "unused" — the point is `tx` was never consumed
    }

    // -----------------------------------------------------------------
    // Task 3.5 [Req: JoinedChannel Dispatch — "exactly one reader loop
    // exists"]. Structural/source-scan test, same technique as codec.rs's
    // `no_recovery_api_surface`.
    // -----------------------------------------------------------------

    #[test]
    fn exactly_one_tokio_spawn_reader_loop_in_this_module() {
        let source = include_str!("connection.rs");
        // Only the PRODUCTION portion of the file counts — this module's own
        // tests legitimately spawn a fake-node task and the assertion string
        // below legitimately contains the substring being counted.
        let production_source = source
            .split("#[cfg(test)]")
            .next()
            .expect("split must yield at least the production portion");
        let spawn_count = production_source.matches("tokio::spawn(").count();
        assert_eq!(
            spawn_count, 1,
            "connection.rs's production code must contain exactly one tokio::spawn — the sole \
             QUIC reader/dispatch loop (design.md D9: no second reader task)"
        );
    }

    // -----------------------------------------------------------------
    // Tasks 3.4/3.5 integration: a real local QUIC connection (fake node)
    // through `connect_to_node`, proving the AppHandle-generic signature,
    // the single spawned loop, the oneshot correlation, and the
    // `voice://joined` event emission end to end.
    // -----------------------------------------------------------------

    /// Connects to a fake node that sends `joined` after Welcome; returns
    /// the `voice://joined` payload the web UI receives.
    async fn emitted_joined_payload(joined: JoinedChannelMessage) -> String {
        let node = crate::test_support::FakeNode::bind().await;
        let node_addr = node.addr;
        let expected_channel_id = joined.channel_id;

        // Keeps the fake node's QUIC connection alive until the test has
        // finished reading from it. Dropping the connection right after the
        // last `write_all` races the client's read against quinn tearing
        // the stream down (an implicit RESET_STREAM), which would starve
        // the client's recv loop of the bytes that were "sent" but not yet
        // actually flushed/acked on the wire.
        let (keep_alive_tx, keep_alive_rx) = oneshot::channel::<()>();

        let server_task = tokio::spawn(async move {
            let (_conn, mut send, mut recv) = node.accept_bi().await;

            let hello: ClientMessage = crate::test_support::recv_framed(&mut recv).await;
            assert!(matches!(hello, ClientMessage::Hello(_)), "first message must be Hello");

            let welcome = ServerMessage::Welcome(WelcomeMessage {
                node_id: NodeId::new(),
                protocol_version: entropy_protocol::constants::PROTOCOL_VERSION,
                session_id: SessionId::new(),
                server_time: chrono::Utc::now(),
            });
            crate::test_support::send_framed(&mut send, &welcome).await;

            // Give the client time to finish connect_to_node and spin up
            // its recv loop before sending the next message on the stream.
            tokio::time::sleep(Duration::from_millis(150)).await;

            crate::test_support::send_framed(&mut send, &ServerMessage::JoinedChannel(joined)).await;

            let _ = keep_alive_rx.await;
        });

        let app = crate::test_support::make_test_app();
        let handle = app.handle().clone();

        let (event_tx, event_rx) = std::sync::mpsc::channel::<String>();
        app.listen(EVENT_VOICE_JOINED, move |event| {
            let _ = event_tx.send(event.payload().to_string());
        });

        connect_to_node(app.state::<AppState>(), handle, "127.0.0.1".to_string(), 0, node_addr.port(), None)
            .await
            .expect("connect_to_node must succeed against the fake node");

        // Installed after connecting: connect clears any previous join state.
        // The node sends JoinedChannel 150 ms after Welcome.
        let (join_tx, join_rx) = oneshot::channel();
        *app.state::<AppState>().pending_join.lock().await =
            Some(PendingJoin { channel_id: expected_channel_id, reply: join_tx });

        let received = tokio::time::timeout(Duration::from_secs(5), join_rx)
            .await
            .expect("pending_join oneshot must resolve without hanging")
            .expect("oneshot sender must not be dropped");
        assert_eq!(received.channel_id, expected_channel_id);

        let emitted = tokio::task::spawn_blocking(move || event_rx.recv_timeout(Duration::from_secs(5)))
            .await
            .expect("blocking recv task must not panic")
            .expect("voice://joined event must be emitted");

        let _ = keep_alive_tx.send(());
        server_task.await.expect("fake node task must not panic");
        emitted
    }

    #[tokio::test]
    async fn connect_to_node_dispatches_joined_channel_and_emits_event() {
        let expected_channel_id = ChannelId::new();
        let emitted = emitted_joined_payload(sample_joined(expected_channel_id)).await;
        let emitted_msg: VoiceJoinedEvent =
            serde_json::from_str(&emitted).expect("emitted payload must deserialize");
        assert_eq!(emitted_msg.channel_id, expected_channel_id);
    }

    /// S7: the bind key never reaches the web UI; the fields it uses remain.
    #[tokio::test]
    async fn the_voice_joined_event_does_not_carry_the_bind_key() {
        let channel_id = ChannelId::new();
        let peer = entropy_protocol::types::UserInfo { user_id: entropy_protocol::types::UserId::new(), username: "peer".into() };
        let mut joined = sample_joined(channel_id);
        joined.existing_participants = vec![peer.clone()];
        let encoded_key = serde_json::to_value(&joined.voice_bind_key).unwrap().as_str().unwrap().to_string();

        let emitted = emitted_joined_payload(joined).await;

        assert!(!emitted.contains(&encoded_key), "the key must not reach the web UI: {emitted}");
        let value: serde_json::Value = serde_json::from_str(&emitted).unwrap();
        assert!(value.get("voice_bind_key").is_none(), "no voice_bind_key field: {emitted}");
        assert_eq!(value["channel_id"], serde_json::json!(channel_id.to_string()));
        assert_eq!(value["channel_type"], serde_json::to_value(ChannelType::Voice).unwrap());
        assert_eq!(value["existing_participants"], serde_json::to_value(vec![peer]).unwrap());
    }

    // -----------------------------------------------------------------
    // S3 — disconnect, reconnect and node-side close stop voice and clear
    // every voice and connection field.
    // -----------------------------------------------------------------

    use crate::test_support::{
        assert_no_connection_state, connect, eventually, join, make_test_app_without_audio, FakeNode,
    };

    async fn voice_probe(state: &AppState) -> crate::voice::session::SessionProbe {
        state.voice_session.lock().await.as_ref().expect("a voice session").probe()
    }

    fn closed_events(app: &tauri::App<tauri::test::MockRuntime>) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = count.clone();
        app.listen(EVENT_CONNECTION_CLOSED, move |_| {
            c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        count
    }

    #[tokio::test]
    async fn disconnect_stops_voice_and_clears_all_state() {
        let app = make_test_app_without_audio();
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        join(&app, &mut side, ChannelId::new()).await;
        let probe = voice_probe(&app.state::<AppState>()).await;

        disconnect(app.state::<AppState>()).await.expect("disconnect");

        assert!(probe.stopped(), "disconnect must stop the voice session");
        assert_no_connection_state(&app.state::<AppState>()).await;
        let status = get_connection_status(app.state::<AppState>()).await.unwrap();
        assert!(!status.connected);
        tokio::time::timeout(Duration::from_secs(2), side.conn.closed())
            .await
            .expect("the node must see the connection closed");
    }

    #[tokio::test]
    async fn connecting_to_another_node_closes_the_previous_connection_and_voice() {
        let app = make_test_app_without_audio();
        let closed = closed_events(&app);
        let (node1, node2) = (FakeNode::bind().await, FakeNode::bind().await);
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = udp.local_addr().unwrap().port();
        let mut side1 = connect(&app, &node1, port).await;
        join(&app, &mut side1, ChannelId::new()).await;
        let probe = voice_probe(&app.state::<AppState>()).await;

        let _side2 = connect(&app, &node2, port).await;

        tokio::time::timeout(Duration::from_secs(2), side1.conn.closed())
            .await
            .expect("the previous node must see its connection closed");
        assert!(probe.stopped(), "reconnecting must stop the old voice session");
        let state = app.state::<AppState>();
        crate::test_support::assert_no_voice_state(&state).await;

        // The old receive loop ends, but it must not tear down the new connection.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(get_connection_status(app.state::<AppState>()).await.unwrap().connected);
        assert!(state.quic_send.lock().await.is_some());
        assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 0, "a replaced connection is not a close");
    }

    #[tokio::test]
    async fn node_close_cleans_up_and_emits_connection_closed() {
        let app = make_test_app_without_audio();
        let closed = closed_events(&app);
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        join(&app, &mut side, ChannelId::new()).await;
        let probe = voice_probe(&app.state::<AppState>()).await;

        side.conn.close(0u32.into(), b"node_shutdown");

        assert!(
            eventually(|| closed.load(std::sync::atomic::Ordering::SeqCst) == 1).await,
            "connection://closed must be emitted once"
        );
        assert!(probe.stopped(), "a node-side close must stop the voice session");
        assert_no_connection_state(&app.state::<AppState>()).await;
    }

    /// PRESERVE: a user-initiated disconnect is not reported as a node close.
    #[tokio::test]
    async fn disconnect_does_not_emit_connection_closed() {
        let app = make_test_app_without_audio();
        let closed = closed_events(&app);
        let node = FakeNode::bind().await;
        let _side = connect(&app, &node, 0).await;
        disconnect(app.state::<AppState>()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
}
