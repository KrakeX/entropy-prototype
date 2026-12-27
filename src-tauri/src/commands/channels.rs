use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::State;

use entropy_protocol::e2e::E2eChannel;
use entropy_protocol::messages::{ClientMessage, JoinChannelMessage, JoinedChannelMessage, LeaveChannelMessage};
use entropy_protocol::types::ChannelType;

use crate::commands::connection::send_all;
use crate::crypto::e2e_client::offers_for;
use crate::signaling::quic_client;
use crate::state::AppState;
use crate::voice::session::{merge_known_senders, VoiceSession};

/// Bound on the round trip to the node's `JoinedChannel` reply (design.md
/// D9): a real, user-visible error on timeout, never a hang.
const JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParticipantInfo {
    pub user_id: String,
    pub username: String,
    pub is_muted: bool,
    pub is_speaking: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub id: String,
    pub name: String,
    pub participants: Vec<ParticipantInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageId {
    pub id: String,
    pub timestamp: u64,
}

/// Une al cliente al canal de voz especificado e inicia el handshake E2E con los peers.
///
/// Task 3.7 [Req: Real Join Command]: resolves `channel_id` to a real
/// `entropy_protocol::types::ChannelId`, installs a `pending_join` oneshot
/// sender, writes `ClientMessage::JoinChannel` over the existing QUIC
/// connection, and awaits the correlated `JoinedChannel` reply under a
/// bounded timeout — never the placeholder `Err("not implemented")`.
///
/// Task 4.5 [Req: Real Join Command — String-to-ChannelId conversion
/// internal]: resolves `channel_id` per design.md D8's disambiguation —
/// `channel_id.parse()` first (literal-UUID path, G1), falling back to
/// `voice::naming::channel_id_from_name` (typed-name path, G2) when the
/// input is not a valid UUID. A typo therefore derives a different, empty
/// channel with no error — the accepted MVP failure mode (design.md D8).
///
/// Task 3.8 [Req: VoiceSession Lifecycle Shell — state holds exactly one
/// session per join]: `VoiceSession::start()` is awaited to completion
/// BEFORE `state.voice_session`'s mutex is acquired; the mutex is then held
/// only for the non-awaiting store (design.md D5's ordering, restated from
/// #32).
#[tauri::command]
pub async fn join_voice_channel(
    state: State<'_, AppState>,
    channel_id: String,
) -> Result<ChannelInfo, String> {
    tracing::info!("Joining voice channel {}", channel_id);

    let cid: entropy_protocol::types::ChannelId = match channel_id.parse() {
        Ok(id) => id,
        Err(_) => crate::voice::naming::channel_id_from_name(&channel_id),
    };

    // Estado E2E del canal ANTES de enviar JoinChannel: si otro usuario entra justo
    // después y nos manda su oferta, el despachador ya debe poder responderla.
    let auth = state
        .auth
        .read()
        .await
        .clone()
        .ok_or_else(|| "Inicia sesión antes de unirte a un canal".to_string())?;
    *state.e2e.lock().unwrap() = Some(E2eChannel::new(
        auth.identity.clone(),
        auth.user_id,
        cid,
        auth.bff_key,
    ));

    let result = join_inner(&state, cid, channel_id, &auth.token).await;
    if result.is_err() {
        // Un join fallido no debe dejar claves de un canal en el que no estamos.
        *state.e2e.lock().unwrap() = None;
    }
    result
}

/// Resto del join, separado para poder limpiar el estado E2E si algo falla.
async fn join_inner(
    state: &State<'_, AppState>,
    cid: entropy_protocol::types::ChannelId,
    channel_id: String,
    my_token: &str,
) -> Result<ChannelInfo, String> {
    // Install the pending_join sender BEFORE writing JoinChannel — the
    // recv loop could in principle dispatch the reply before this async fn
    // resumes from the QUIC write, so the waiter must already be in place.
    let (join_tx, join_rx) = tokio::sync::oneshot::channel::<JoinedChannelMessage>();
    *state.pending_join.lock().await = Some(join_tx);

    let join_msg = ClientMessage::JoinChannel(JoinChannelMessage {
        channel_id: cid,
        channel_type: ChannelType::Voice,
    });

    {
        let mut send_guard = state.quic_send.lock().await;
        let send = send_guard
            .as_mut()
            .ok_or_else(|| "no hay conexión QUIC activa — conéctate a un nodo primero".to_string())?;
        quic_client::send_framed(send, &join_msg)
            .await
            .map_err(|e| format!("error enviando JoinChannel: {e}"))?;
    }

    let joined = tokio::time::timeout(JOIN_TIMEOUT, join_rx)
        .await
        .map_err(|_| {
            "tiempo de espera agotado esperando JoinedChannel del nodo".to_string()
        })?
        .map_err(|_| {
            "el canal de correlación de join se cerró antes de recibir una respuesta".to_string()
        })?;

    let self_id = state
        .self_user_id
        .read()
        .await
        .ok_or_else(|| "no hay self_user_id — ¿está conectado el cliente?".to_string())?;
    let (node_ip, port_udp) = {
        let conn = state.current_connection.read().await;
        let conn = conn
            .as_ref()
            .ok_or_else(|| "no hay conexión activa al nodo".to_string())?;
        (conn.ip.clone(), conn.port_udp)
    };

    // Intercambio de claves: ofertas a quienes ya estaban en el canal. Sus
    // respuestas (Answer + SenderKey) las procesa el despachador de connection.rs.
    let peers: Vec<_> = joined.existing_participants.iter().map(|p| p.user_id).collect();
    let offers = offers_for(cid, my_token, &peers);
    send_all(&state.quic_send, &offers)
        .await
        .map_err(|e| format!("error enviando ofertas de cifrado: {e}"))?;

    // D5 ordering: start() completes fully BEFORE the voice_session mutex
    // is ever touched.
    let session = VoiceSession::start(
        &node_ip,
        port_udp,
        cid,
        self_id,
        state.e2e.clone(),
        state.mic_muted.clone(),
        state.audio_muted.clone(),
    )
    .await
    .map_err(|e| format!("no se pudo iniciar la sesión de voz: {e}"))?;

    // Task 3.6: seed the mixer's known-sender set from the participants the
    // node reports were already in the channel. Clones just the
    // `Arc<Mutex<HashSet<UserId>>>` handle rather than calling
    // `session.seed_known_senders(...).await` (which would hold `&session`
    // across the `.await`): `VoiceSession` is deliberately `!Sync` (its
    // ring halves use `Cell` internally, single-owner by design per
    // design.md D5), and a Tauri command's future must be `Send` — holding
    // `&VoiceSession` across an await here would make this command's
    // future non-`Send` and fail to compile against `generate_handler!`.
    let known_senders = Arc::clone(&session.known_senders);
    {
        let mut known = known_senders.lock().await;
        merge_known_senders(&mut known, joined.existing_participants.iter().map(|p| p.user_id));
    }

    // Mutex held only for the non-awaiting store (design.md D5).
    *state.voice_session.lock().await = Some(session);
    *state.current_voice_channel.write().await = Some(channel_id.clone());

    let participants = joined
        .existing_participants
        .iter()
        .map(|p| ParticipantInfo {
            user_id: p.user_id.to_string(),
            username: p.username.clone(),
            is_muted: false,
            is_speaking: false,
        })
        .collect();

    Ok(ChannelInfo {
        id: cid.to_string(),
        name: channel_id,
        participants,
    })
}

/// Abandona el canal de voz actual: avisa al nodo (los demás rotan sus claves),
/// detiene el audio y borra las claves E2E del canal.
#[tauri::command]
pub async fn leave_voice_channel(state: State<'_, AppState>) -> Result<(), String> {
    tracing::info!("Leaving voice channel");
    let channel_id = state.e2e.lock().unwrap().as_ref().map(|c| c.channel_id());

    if let Some(cid) = channel_id {
        let leave = ClientMessage::LeaveChannel(LeaveChannelMessage { channel_id: cid });
        if let Err(e) = send_all(&state.quic_send, &[leave]).await {
            tracing::warn!(error = %e, "no se pudo avisar la salida al nodo");
        }
    }

    // Primero cortar el audio, después olvidar las claves.
    let session = state.voice_session.lock().await.take();
    if let Some(session) = session {
        session
            .stop()
            .await
            .map_err(|e| format!("error deteniendo la sesión de voz: {e}"))?;
    }
    *state.e2e.lock().unwrap() = None;
    *state.current_voice_channel.write().await = None;
    Ok(())
}

/// Envía un mensaje de texto al canal especificado a través de la conexión QUIC.
/// El mensaje se cifra E2E antes de enviarse.
#[tauri::command]
pub async fn send_text_message(
    state: State<'_, AppState>,
    channel_id: String,
    content: String,
) -> Result<MessageId, String> {
    tracing::info!("Sending message to channel {}", channel_id);
    let _ = (&state, &content);
    Err("not implemented".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::connection::connect_to_node;
    use entropy_protocol::messages::{ServerMessage, WelcomeMessage};
    use entropy_protocol::types::{ChannelId, NodeId, SessionId, UserInfo};
    use std::time::Duration;
    use tauri::Manager;

    // -----------------------------------------------------------------
    // Task 3.7 [Req: Real Join Command — String-to-ChannelId conversion is
    // internal to the command]. Structural/source-scan test, same
    // technique as codec.rs's `no_recovery_api_surface` — proves the
    // conversion happens inside `join_voice_channel`, not delegated to a
    // frontend caller that would have to pre-convert.
    // -----------------------------------------------------------------

    #[test]
    fn channel_id_conversion_happens_inside_join_voice_channel() {
        let source = include_str!("channels.rs");
        let fn_start = source
            .find("pub async fn join_voice_channel")
            .expect("join_voice_channel must exist in this file");
        let fn_body = &source[fn_start..];
        let fn_end = fn_body
            .find("\n/// Abandona")
            .expect("must find the next command's doc comment to bound the function body");
        let fn_body = &fn_body[..fn_end];

        assert!(
            fn_body.contains("channel_id: String"),
            "join_voice_channel must take the raw channel_id as a String from the frontend"
        );
        assert!(
            fn_body.contains(".parse()"),
            "the String→ChannelId conversion (.parse()) must happen inside join_voice_channel's \
             own body, not before this command is called"
        );
        assert!(
            fn_body.contains("naming::channel_id_from_name"),
            "task 4.5: the typed-name fallback (design.md D8's disambiguation) must be wired \
             inside join_voice_channel's own body"
        );
    }

    // -----------------------------------------------------------------
    // Task 3.7 [Req: Real Join Command — no longer "not implemented"].
    // Updated by task 4.5: a non-UUID channel_id is NO LONGER a parse
    // rejection (design.md D8's typed-name fallback resolves it instead).
    // With no active QUIC connection, it now fails one step later — still
    // fast, still a real error, never a hang.
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn join_voice_channel_with_a_non_uuid_channel_id_falls_back_to_name_derivation_without_hanging()
    {
        let app = crate::test_support::make_test_app();

        let result = tokio::time::timeout(
            Duration::from_secs(2),
            join_voice_channel(app.state::<AppState>(), "not-a-uuid".to_string()),
        )
        .await
        .expect("a non-UUID channel_id must resolve via name-derivation fast, never hang");

        // No QUIC connection is active in this test, so the typed-name
        // fallback succeeds (it is pure, no I/O) and the command instead
        // fails one step later, at the QUIC-send guard.
        let err = result.expect_err("with no active QUIC connection, the join must still fail");
        assert_ne!(err, "not implemented", "the placeholder error must be gone");
        assert!(!err.is_empty());
    }

    /// Task 3.7 [Req: Real Join Command — real error on timeout, not a
    /// hang]. The node accepts the connection and replies to Hello but
    /// never sends `JoinedChannel` — `join_voice_channel` must return a
    /// real, bounded, non-hanging error.
    #[tokio::test]
    async fn join_voice_channel_times_out_with_a_real_error_when_node_never_replies() {
        let app = crate::test_support::make_test_app();
        let node = crate::test_support::FakeNode::bind().await;
        let node_port = node.addr.port();

        let (keep_alive_tx, keep_alive_rx) = tokio::sync::oneshot::channel::<()>();
        let server_task = tokio::spawn(async move {
            let (_conn, mut send, mut recv) = node.accept_bi().await;
            let _hello: ClientMessage = crate::test_support::recv_framed(&mut recv).await;
            let welcome = ServerMessage::Welcome(WelcomeMessage {
                node_id: NodeId::new(),
                protocol_version: entropy_protocol::constants::PROTOCOL_VERSION,
                session_id: SessionId::new(),
                server_time: chrono::Utc::now(),
            });
            crate::test_support::send_framed(&mut send, &welcome).await;

            // Read (and discard) the JoinChannel the client sends, but
            // deliberately never reply — that is the whole point of this
            // test.
            let _join_channel: ClientMessage = crate::test_support::recv_framed(&mut recv).await;

            let _ = keep_alive_rx.await;
        });

        let handle = app.handle().clone();
        connect_to_node(app.state::<AppState>(), handle, "127.0.0.1".to_string(), 0, node_port, None)
            .await
            .expect("connect_to_node must succeed against the fake node");

        let channel_id = ChannelId::new();
        let result = tokio::time::timeout(
            Duration::from_secs(8),
            join_voice_channel(app.state::<AppState>(), channel_id.to_string()),
        )
        .await
        .expect("join_voice_channel must return within its own bounded timeout, never hang past it");

        let err = result.expect_err("a JoinedChannel that never arrives must be a real error");
        assert!(!err.is_empty());
        assert!(
            err.contains("tiempo") || err.to_lowercase().contains("timeout"),
            "the timeout error message must be specific about what happened, got: {err}"
        );

        assert!(
            app.state::<AppState>().voice_session.lock().await.is_none(),
            "a timed-out join must never leave a VoiceSession stored"
        );

        let _ = keep_alive_tx.send(());
        server_task.await.expect("fake node task must not panic");
    }

    /// Task 3.7 main scenario + Task 3.8 [Req: VoiceSession Lifecycle Shell
    /// — state holds exactly one session per join]. Full round trip: Hello
    /// → Welcome → JoinChannel → JoinedChannel(with one participant).
    /// `VoiceSession::start()`'s cpal step is hardware-dependent (inherited
    /// from Phase 2/PR2, same dual-outcome discipline used throughout this
    /// crate's tests) — both real outcomes are asserted concretely.
    #[tokio::test]
    async fn join_voice_channel_full_flow_stores_exactly_one_session_or_reports_a_real_error() {
        let app = crate::test_support::make_test_app();
        let node = crate::test_support::FakeNode::bind().await;
        let node_port = node.addr.port();

        let channel_id = ChannelId::new();
        let expected_participant = UserInfo {
            user_id: entropy_protocol::types::UserId::new(),
            username: "peer-one".to_string(),
        };
        let expected_participant_for_server = expected_participant.clone();

        let (keep_alive_tx, keep_alive_rx) = tokio::sync::oneshot::channel::<()>();
        let server_task = tokio::spawn(async move {
            let (_conn, mut send, mut recv) = node.accept_bi().await;
            let _hello: ClientMessage = crate::test_support::recv_framed(&mut recv).await;
            let welcome = ServerMessage::Welcome(WelcomeMessage {
                node_id: NodeId::new(),
                protocol_version: entropy_protocol::constants::PROTOCOL_VERSION,
                session_id: SessionId::new(),
                server_time: chrono::Utc::now(),
            });
            crate::test_support::send_framed(&mut send, &welcome).await;

            let join_channel_msg: ClientMessage = crate::test_support::recv_framed(&mut recv).await;
            match join_channel_msg {
                ClientMessage::JoinChannel(m) => {
                    assert_eq!(m.channel_id, channel_id, "the node must receive the same channel_id requested");
                }
                other => panic!("expected ClientMessage::JoinChannel, got {other:?}"),
            }

            let joined = ServerMessage::JoinedChannel(JoinedChannelMessage {
                channel_id,
                channel_type: ChannelType::Voice,
                existing_participants: vec![expected_participant_for_server],
            });
            crate::test_support::send_framed(&mut send, &joined).await;

            let _ = keep_alive_rx.await;
        });

        let handle = app.handle().clone();
        connect_to_node(app.state::<AppState>(), handle, "127.0.0.1".to_string(), 0, node_port, None)
            .await
            .expect("connect_to_node must succeed against the fake node");

        let result = tokio::time::timeout(
            Duration::from_secs(15),
            join_voice_channel(app.state::<AppState>(), channel_id.to_string()),
        )
        .await
        .expect("join_voice_channel must not hang past its own bounded timeouts");

        match result {
            Ok(info) => {
                assert_eq!(info.id, channel_id.to_string());
                assert_eq!(info.participants.len(), 1);
                assert_eq!(info.participants[0].user_id, expected_participant.user_id.to_string());
                assert_eq!(info.participants[0].username, expected_participant.username);

                let state = app.state::<AppState>();
                let guard = state.voice_session.lock().await;
                let session = guard.as_ref().expect("a successful join must store exactly one VoiceSession");
                assert_eq!(session.channel_id, channel_id, "the stored session must be scoped to the joined channel");

                let known = session.known_senders.lock().await;
                assert!(
                    known.contains(&expected_participant.user_id),
                    "task 3.6: the mixer's known-sender set must be seeded from existing_participants"
                );
            }
            Err(e) => {
                // No usable audio hardware in this environment (same
                // dual-outcome discipline as session.rs/capture.rs/
                // playback.rs's own tests) — VoiceSession::start() failed,
                // so nothing must have been stored.
                assert!(!e.is_empty(), "start() failure must surface a real, non-empty error");
                assert!(
                    app.state::<AppState>().voice_session.lock().await.is_none(),
                    "a failed VoiceSession::start() must never leave a stored session behind"
                );
            }
        }

        let _ = keep_alive_tx.send(());
        server_task.await.expect("fake node task must not panic");
    }

    /// Task 4.5 [Req: Real Join Command — String-to-ChannelId conversion is
    /// internal]. design.md D8's disambiguation: a `channel_id` that is NOT
    /// a literal UUID (typed-name path, G2) must be resolved via
    /// `voice::naming::channel_id_from_name` INSIDE `join_voice_channel` —
    /// never left as a raw string, never a freshly-random UUID — and that
    /// exact derived id is what must reach the wire in
    /// `ClientMessage::JoinChannel`.
    #[tokio::test]
    async fn join_voice_channel_resolves_a_typed_name_via_naming_derivation_when_not_a_literal_uuid()
    {
        let app = crate::test_support::make_test_app();
        let node = crate::test_support::FakeNode::bind().await;
        let node_port = node.addr.port();

        let typed_name = "  Sala de Prueba ".to_string();
        let expected_cid = crate::voice::naming::channel_id_from_name(&typed_name);

        let (keep_alive_tx, keep_alive_rx) = tokio::sync::oneshot::channel::<()>();
        let server_task = tokio::spawn(async move {
            let (_conn, mut send, mut recv) = node.accept_bi().await;
            let _hello: ClientMessage = crate::test_support::recv_framed(&mut recv).await;
            let welcome = ServerMessage::Welcome(WelcomeMessage {
                node_id: NodeId::new(),
                protocol_version: entropy_protocol::constants::PROTOCOL_VERSION,
                session_id: SessionId::new(),
                server_time: chrono::Utc::now(),
            });
            crate::test_support::send_framed(&mut send, &welcome).await;

            let join_channel_msg: ClientMessage = crate::test_support::recv_framed(&mut recv).await;
            match join_channel_msg {
                ClientMessage::JoinChannel(m) => {
                    assert_eq!(
                        m.channel_id, expected_cid,
                        "the wire message must carry the NAME-DERIVED ChannelId, never a raw \
                         string and never a freshly-random UUID"
                    );
                }
                other => panic!("expected ClientMessage::JoinChannel, got {other:?}"),
            }

            let joined = ServerMessage::JoinedChannel(JoinedChannelMessage {
                channel_id: expected_cid,
                channel_type: ChannelType::Voice,
                existing_participants: vec![],
            });
            crate::test_support::send_framed(&mut send, &joined).await;

            let _ = keep_alive_rx.await;
        });

        let handle = app.handle().clone();
        connect_to_node(app.state::<AppState>(), handle, "127.0.0.1".to_string(), 0, node_port, None)
            .await
            .expect("connect_to_node must succeed against the fake node");

        let result = tokio::time::timeout(
            Duration::from_secs(15),
            join_voice_channel(app.state::<AppState>(), typed_name.clone()),
        )
        .await
        .expect("join_voice_channel must not hang past its own bounded timeouts");

        // VoiceSession::start() is hardware-dependent (same dual-outcome
        // discipline as the other integration tests in this file). The
        // disambiguation assertion already ran inside the fake node task
        // above regardless of which branch this resolves to.
        match result {
            Ok(info) => assert_eq!(info.id, expected_cid.to_string()),
            Err(e) => assert!(!e.is_empty()),
        }

        let _ = keep_alive_tx.send(());
        // Bounded, not an unconditional await: on unfixed code the client
        // never writes JoinChannel (it fails at `.parse()` first), so the
        // fake node would block forever on `recv_framed` — this timeout
        // turns that into a clean, fast RED failure instead of a hang.
        tokio::time::timeout(Duration::from_secs(5), server_task)
            .await
            .expect("fake node task must complete — if it hangs, join_voice_channel never wrote JoinChannel, meaning the typed-name fallback did not run")
            .expect("fake node task must not panic");
    }
}
