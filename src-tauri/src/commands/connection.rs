use entropy_protocol::messages::{ClientMessage, HelloMessage, JoinedChannelMessage, ServerMessage};
use entropy_protocol::types::UserId;
use serde::{Deserialize, Serialize};
use tauri::{Emitter, State};
use tokio::sync::{oneshot, Mutex};
use crate::signaling::quic_client;
use crate::state::{AppState, NodeConnection};

/// Tauri event emitted on the frontend once `ServerMessage::JoinedChannel`
/// is dispatched (design.md D9).
const EVENT_VOICE_JOINED: &str = "voice://joined";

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
) -> Result<ConnectionInfo, String> {
    tracing::info!("Connecting to node {}  udp={} quic={}", ip, port_udp, port_quic);

    // 1. Establecer conexión QUIC
    let connection = quic_client::connect(&ip, port_quic)
        .await
        .map_err(|e| format!("No se pudo conectar al nodo: {e}"))?;

    // 2. Abrir stream bidireccional de señalización
    let (mut send, mut recv) = connection
        .open_bi()
        .await
        .map_err(|e| format!("Error abriendo stream de señalización: {e}"))?;

    // 3. Enviar Hello — el user_id es efímero para esta sesión
    let user_id = UserId::new();
    let hello = ClientMessage::Hello(HelloMessage {
        user_id,
        protocol_version: entropy_protocol::constants::PROTOCOL_VERSION,
        session_token: "stub".to_string(),
    });

    quic_client::send_framed(&mut send, &hello)
        .await
        .map_err(|e| format!("Error enviando Hello: {e}"))?;

    // Persistir el user_id EXACTO enviado en Hello: el SFU aprende la
    // dirección UDP y excluye al emisor propio keyed por este id, así que
    // una VoiceSession que generara uno nuevo rompería address-learning y
    // self-echo exclusion en silencio (design.md Open Questions).
    *state.self_user_id.write().await = Some(user_id);

    tracing::debug!(user_id = %user_id, "Hello enviado al nodo");

    // 4. Leer Welcome del servidor
    let bytes = quic_client::recv_framed(&mut recv)
        .await
        .map_err(|e| format!("Error recibiendo Welcome: {e}"))?;

    let server_msg: ServerMessage = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Error parseando respuesta del nodo: {e}"))?;

    let welcome = match server_msg {
        ServerMessage::Welcome(w) => w,
        ServerMessage::Error(e) => {
            return Err(format!("Nodo rechazó la conexión: {:?} — {}", e.code, e.message));
        }
        other => {
            return Err(format!("Respuesta inesperada del nodo: {other:?}"));
        }
    };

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
    // Clonado per task 3.4's instruction (D9's dispatch surface): no
    // branch consumes it yet in this slice (join/dispatch/keepalive layer
    // only) — ready for a future dispatch arm (e.g. tearing down the
    // session on a server-initiated LeftChannel/Goodbye), out of Phase 3
    // scope.
    let _voice_session = state.voice_session.clone();
    tokio::spawn(async move {
        tracing::debug!("Iniciando loop de recepción de mensajes del nodo");
        loop {
            match quic_client::recv_framed(&mut recv).await {
                Ok(bytes) => match serde_json::from_slice::<ServerMessage>(&bytes) {
                    Ok(server_msg) => {
                        if let Some(joined) = dispatch_server_message(server_msg, &pending_join).await {
                            if let Err(e) = app.emit(EVENT_VOICE_JOINED, &joined) {
                                tracing::warn!(error = %e, "failed to emit voice://joined event");
                            }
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
    });

    Ok(ConnectionInfo {
        node_id,
        ip,
        port_udp,
        port_quic,
        latency_ms: 0,
        encryption_status: "handshake_ok".to_string(),
    })
}

/// Desconecta del nodo actual, libera recursos de voz y cierra la sesión QUIC.
#[tauri::command]
pub async fn disconnect(state: State<'_, AppState>) -> Result<(), String> {
    tracing::info!("Disconnecting from current node");

    // Cerrar stream de envío
    if let Some(mut send) = state.quic_send.lock().await.take() {
        let _ = send.finish();
    }

    // Cerrar conexión QUIC (el background recv task terminará solo al detectar el cierre)
    if let Some(conn) = state.quic_connection.lock().await.take() {
        conn.close(0u32.into(), b"client_disconnect");
    }

    // Limpiar metadatos de conexión
    *state.current_connection.write().await = None;
    *state.self_user_id.write().await = None;

    tracing::info!("Desconectado del nodo");
    Ok(())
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

/// Task 3.5 [Req: JoinedChannel Dispatch In The Existing Recv Loop]. Extends
/// the recv loop's dispatch: `ServerMessage::JoinedChannel(m)` takes the
/// pending join sender (if one is waiting) and resolves it with `m`;
/// every other variant keeps the pre-existing `debug!` behavior. Returns
/// `Some(m)` on a `JoinedChannel` (so the caller can still emit the
/// `voice://joined` event even when nobody was waiting — e.g. a stray/late
/// server message), `None` otherwise.
///
/// Deliberately free of `tauri::AppHandle` so it is unit-testable with a
/// bare `oneshot` channel — the actual `app.emit(...)` call stays in the
/// spawned loop, the one place that genuinely needs a live `AppHandle`.
pub(crate) async fn dispatch_server_message(
    msg: ServerMessage,
    pending_join: &Mutex<Option<oneshot::Sender<JoinedChannelMessage>>>,
) -> Option<JoinedChannelMessage> {
    match msg {
        ServerMessage::JoinedChannel(joined) => {
            match pending_join.lock().await.take() {
                Some(sender) => {
                    let _ = sender.send(joined.clone());
                }
                None => {
                    tracing::warn!(
                        channel_id = %joined.channel_id,
                        "JoinedChannel recibido sin un join pendiente esperando"
                    );
                }
            }
            Some(joined)
        }
        other => {
            tracing::debug!(?other, "mensaje recibido del nodo");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        }
    }

    #[tokio::test]
    async fn joined_channel_resolves_the_pending_sender() {
        let (tx, rx) = oneshot::channel();
        let pending: Mutex<Option<oneshot::Sender<JoinedChannelMessage>>> = Mutex::new(Some(tx));

        let channel_id = ChannelId::new();
        let result = dispatch_server_message(
            ServerMessage::JoinedChannel(sample_joined(channel_id)),
            &pending,
        )
        .await;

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

    /// Triangulation: no pending sender waiting must not panic and must
    /// still surface the message (so the caller can still emit the event).
    #[tokio::test]
    async fn joined_channel_with_no_pending_sender_does_not_panic() {
        let pending: Mutex<Option<oneshot::Sender<JoinedChannelMessage>>> = Mutex::new(None);
        let channel_id = ChannelId::new();

        let result = dispatch_server_message(
            ServerMessage::JoinedChannel(sample_joined(channel_id)),
            &pending,
        )
        .await;

        assert_eq!(result.map(|m| m.channel_id), Some(channel_id));
    }

    /// Other variants keep the pre-existing `debug!`-only behavior: no
    /// resolution attempt, no panic, `None` returned (no event emitted).
    #[tokio::test]
    async fn non_joined_channel_variant_is_a_no_op() {
        let (tx, rx) = oneshot::channel::<JoinedChannelMessage>();
        let pending: Mutex<Option<oneshot::Sender<JoinedChannelMessage>>> = Mutex::new(Some(tx));

        let result = dispatch_server_message(
            ServerMessage::Pong { echo_timestamp_ms: 1, server_timestamp_ms: 2 },
            &pending,
        )
        .await;

        assert!(result.is_none(), "a non-JoinedChannel variant must not produce an emit payload");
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

    #[tokio::test]
    async fn connect_to_node_dispatches_joined_channel_and_emits_event() {
        let node = crate::test_support::FakeNode::bind().await;
        let node_addr = node.addr;
        let expected_channel_id = ChannelId::new();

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

            let joined = ServerMessage::JoinedChannel(sample_joined(expected_channel_id));
            crate::test_support::send_framed(&mut send, &joined).await;

            let _ = keep_alive_rx.await;
        });

        let app = crate::test_support::make_test_app();
        let handle = app.handle().clone();

        let (event_tx, event_rx) = std::sync::mpsc::channel::<String>();
        app.listen(EVENT_VOICE_JOINED, move |event| {
            let _ = event_tx.send(event.payload().to_string());
        });

        let (join_tx, join_rx) = oneshot::channel();
        *app.state::<AppState>().pending_join.lock().await = Some(join_tx);

        connect_to_node(app.state::<AppState>(), handle, "127.0.0.1".to_string(), 0, node_addr.port())
            .await
            .expect("connect_to_node must succeed against the fake node");

        let received = tokio::time::timeout(Duration::from_secs(5), join_rx)
            .await
            .expect("pending_join oneshot must resolve without hanging")
            .expect("oneshot sender must not be dropped");
        assert_eq!(received.channel_id, expected_channel_id);

        let emitted = tokio::task::spawn_blocking(move || event_rx.recv_timeout(Duration::from_secs(5)))
            .await
            .expect("blocking recv task must not panic")
            .expect("voice://joined event must be emitted");
        let emitted_msg: JoinedChannelMessage =
            serde_json::from_str(&emitted).expect("emitted payload must deserialize");
        assert_eq!(emitted_msg.channel_id, expected_channel_id);

        let _ = keep_alive_tx.send(());
        server_task.await.expect("fake node task must not panic");
    }
}
