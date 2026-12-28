use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::State;

use entropy_protocol::e2e::E2eChannel;
use entropy_protocol::messages::{ClientMessage, JoinChannelMessage, JoinedChannelMessage, LeaveChannelMessage};
use entropy_protocol::types::{ChannelId, ChannelType, UserId};
use entropy_protocol::voice_bind::VoiceBindKey;

use crate::commands::connection::send_all;
use crate::crypto::e2e_client::offers_for;
use crate::signaling::quic_client;
use crate::state::AppState;
use crate::voice::session::{merge_known_senders, VoiceSession};

/// Bound on the round trip to the node's `JoinedChannel` reply (design.md
/// D9): a real, user-visible error on timeout, never a hang.
const JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Cota para avisar `LeaveChannel` al nodo: salir nunca espera a un nodo caído.
const LEAVE_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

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
    // Un solo join/leave/connect/disconnect/logout a la vez (S3).
    let _lifecycle = state.lifecycle.lock().await;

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

    // Si ya estamos en un canal, primero salir de él: LeaveChannel, audio
    // detenido y claves viejas borradas. Recién después se instalan las nuevas.
    if let Err(e) = teardown_voice(&state, true).await {
        tracing::warn!(error = %e, "error al salir del canal anterior");
    }

    // Cada unión es un `E2eChannel` nuevo (S8): su nonce entra en las claves de
    // par, así que nada grabado de una unión anterior se abre en esta.
    *state.e2e.lock().unwrap() = Some(E2eChannel::new(
        auth.identity.clone(),
        auth.user_id,
        cid,
        auth.bff_key,
    ));
    state.trace(|| format!("keys_installed:{cid}"));

    let mut join_sent = false;
    let result = join_inner(&state, cid, channel_id, &auth.identity_token, &mut join_sent).await;
    if result.is_err() {
        // Un join fallido no deja sesión, claves, canal ni join pendiente; si el
        // nodo ya recibió JoinChannel, se le avisa la salida.
        if let Err(e) = teardown_voice(&state, join_sent).await {
            tracing::warn!(error = %e, "error limpiando un join fallido");
        }
    }
    result
}

/// Resto del join, separado para poder limpiar el estado E2E si algo falla.
async fn join_inner(
    state: &State<'_, AppState>,
    cid: entropy_protocol::types::ChannelId,
    channel_id: String,
    my_identity_token: &str,
    join_sent: &mut bool,
) -> Result<ChannelInfo, String> {
    // Install the pending_join sender BEFORE writing JoinChannel — the
    // recv loop could in principle dispatch the reply before this async fn
    // resumes from the QUIC write, so the waiter must already be in place.
    let (join_tx, join_rx) = tokio::sync::oneshot::channel::<JoinedChannelMessage>();
    *state.pending_join.lock().await = Some(crate::state::PendingJoin { channel_id: cid, reply: join_tx });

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
        *join_sent = true;
    }
    state.trace(|| format!("join_sent:{cid}"));

    // Si la conexión muere mientras esperamos, el join falla enseguida (no al
    // agotar JOIN_TIMEOUT) y suelta el lock del ciclo de vida para que el loop
    // de recepción pueda limpiar.
    let connection = state
        .quic_connection
        .lock()
        .await
        .clone()
        .ok_or_else(|| "no hay conexión activa al nodo".to_string())?;
    let joined = tokio::select! {
        reply = tokio::time::timeout(JOIN_TIMEOUT, join_rx) => reply
            .map_err(|_| {
                "tiempo de espera agotado esperando JoinedChannel del nodo".to_string()
            })?
            .map_err(|_| {
                "el canal de correlación de join se cerró antes de recibir una respuesta".to_string()
            })?,
        _ = connection.closed() => {
            return Err("la conexión con el nodo se cerró antes de unirse al canal".to_string());
        }
    };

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
    // Las arma el `E2eChannel` instalado para ESTA unión (su nonce va en el payload).
    let peers: Vec<_> = joined.existing_participants.iter().map(|p| p.user_id).collect();
    let offers = state
        .e2e
        .lock()
        .unwrap()
        .as_ref()
        .filter(|e2e| e2e.channel_id() == cid)
        .map(|e2e| offers_for(e2e, my_identity_token, &peers))
        .ok_or_else(|| "el estado de cifrado del canal ya no está".to_string())?;
    send_all(&state.quic_send, &offers)
        .await
        .map_err(|e| format!("error enviando ofertas de cifrado: {e}"))?;

    // D5 ordering: start() completes fully BEFORE the voice_session mutex
    // is ever touched.
    let session = start_voice_session(state, &node_ip, port_udp, cid, self_id, joined.voice_bind_key.clone())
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
/// detiene el audio y borra las claves E2E del canal. El estado queda limpio
/// aunque el nodo no responda o detener el audio falle; ese error se devuelve.
#[tauri::command]
pub async fn leave_voice_channel(state: State<'_, AppState>) -> Result<(), String> {
    tracing::info!("Leaving voice channel");
    let _lifecycle = state.lifecycle.lock().await;
    teardown_voice(&state, true).await
}

/// Cierre único del estado de voz, usado por leave, join, connect, disconnect,
/// logout y el loop de recepción. El llamador ya tiene `state.lifecycle`.
///
/// En orden: avisa `LeaveChannel` al nodo (si `notify_node`), detiene el
/// audio, borra las claves E2E, el canal actual y el join pendiente. Siempre
/// limpia todo; devuelve el error de `stop()` si lo hubo.
pub(crate) async fn teardown_voice(state: &AppState, notify_node: bool) -> Result<(), String> {
    let session = state.voice_session.lock().await.take();
    let channel_id = state
        .e2e
        .lock()
        .unwrap()
        .as_ref()
        .map(|c| c.channel_id())
        .or(session.as_ref().map(|s| s.channel_id));

    if notify_node {
        if let Some(cid) = channel_id {
            let leave = ClientMessage::LeaveChannel(LeaveChannelMessage { channel_id: cid });
            match tokio::time::timeout(LEAVE_SEND_TIMEOUT, send_all(&state.quic_send, &[leave])).await {
                Ok(Ok(())) => state.trace(|| format!("leave_sent:{cid}")),
                Ok(Err(e)) => tracing::warn!(error = %e, "no se pudo avisar la salida al nodo"),
                Err(_) => tracing::warn!("el nodo no aceptó la salida a tiempo"),
            }
        }
    }

    // Primero cortar el audio, después olvidar las claves.
    let mut result = Ok(());
    if let Some(session) = session {
        if let Err(e) = session.stop().await {
            result = Err(format!("error deteniendo la sesión de voz: {e}"));
        }
        state.trace(|| "voice_stopped".to_string());
    }
    if state.e2e.lock().unwrap().take().is_some() {
        state.trace(|| "keys_dropped".to_string());
    }
    *state.current_voice_channel.write().await = None;
    *state.pending_join.lock().await = None;
    result
}

/// Arranca la sesión de voz; en tests puede ser sin hardware de audio o fallar.
async fn start_voice_session(
    state: &AppState,
    node_ip: &str,
    port_udp: u16,
    cid: ChannelId,
    self_id: UserId,
    bind_key: VoiceBindKey,
) -> anyhow::Result<VoiceSession> {
    #[cfg(test)]
    {
        let mode = *state.test_audio.lock().unwrap();
        match mode {
            crate::state::TestAudio::WithoutAudio => {
                return VoiceSession::start_without_audio(node_ip, port_udp, cid, self_id, bind_key).await;
            }
            crate::state::TestAudio::Rings => {
                let (session, rings) = VoiceSession::start_with_test_rings(
                    node_ip,
                    port_udp,
                    cid,
                    self_id,
                    bind_key,
                    state.e2e.clone(),
                    state.mic_muted.clone(),
                    state.audio_muted.clone(),
                )
                .await?;
                *state.test_rings.lock().unwrap() = Some(rings);
                return Ok(session);
            }
            crate::state::TestAudio::Fail => anyhow::bail!("audio de prueba no disponible"),
            crate::state::TestAudio::Real => {}
        }
    }
    VoiceSession::start(
        node_ip,
        port_udp,
        cid,
        self_id,
        bind_key,
        state.e2e.clone(),
        state.mic_muted.clone(),
        state.audio_muted.clone(),
    )
    .await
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
                voice_bind_key: entropy_protocol::voice_bind::VoiceBindKey::generate(),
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
                voice_bind_key: entropy_protocol::voice_bind::VoiceBindKey::generate(),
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

    // -----------------------------------------------------------------
    // S3 — one voice session at a time. Sessions without audio hardware
    // (`TestAudio::WithoutAudio`), real QUIC against the fake node.
    // -----------------------------------------------------------------

    use crate::test_support::{assert_no_voice_state, connect, join, make_test_app_without_audio, FakeNode};

    async fn voice_probe(state: &AppState) -> crate::voice::session::SessionProbe {
        state.voice_session.lock().await.as_ref().expect("a voice session").probe()
    }

    fn position(log: &[String], event: &str) -> usize {
        log.iter().position(|e| e == event).unwrap_or_else(|| panic!("missing step {event} in {log:?}"))
    }

    #[tokio::test]
    async fn switching_channels_leaves_the_old_one_before_joining_the_new_one() {
        let app = make_test_app_without_audio();
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        let state = app.state::<AppState>();

        let (a, b) = (ChannelId::new(), ChannelId::new());
        join(&app, &mut side, a).await;
        let old = voice_probe(&state).await;
        state.trace_log.lock().unwrap().clear();

        let (result, ()) = tokio::join!(join_voice_channel(app.state::<AppState>(), b.to_string()), async {
            match side.next(5).await {
                ClientMessage::LeaveChannel(m) => assert_eq!(m.channel_id, a, "must leave the old channel"),
                other => panic!("expected LeaveChannel(A) first, got {other:?}"),
            }
            match side.next(5).await {
                ClientMessage::JoinChannel(m) => assert_eq!(m.channel_id, b),
                other => panic!("expected JoinChannel(B), got {other:?}"),
            }
            assert!(old.stopped(), "the old session must be stopped before JoinChannel(B)");
            side.reply_joined(b).await;
        });
        result.expect("the switch must succeed");

        let log = state.trace_log.lock().unwrap().clone();
        let leave = position(&log, &format!("leave_sent:{a}"));
        let stopped = position(&log, "voice_stopped");
        let dropped = position(&log, "keys_dropped");
        let installed = position(&log, &format!("keys_installed:{b}"));
        let join_sent = position(&log, &format!("join_sent:{b}"));
        assert!(leave < stopped && stopped < dropped && dropped < installed && installed < join_sent, "{log:?}");

        assert_eq!(state.e2e.lock().unwrap().as_ref().map(|c| c.channel_id()), Some(b));
        assert_eq!(state.voice_session.lock().await.as_ref().map(|s| s.channel_id), Some(b));
        assert_eq!(state.current_voice_channel.read().await.clone(), Some(b.to_string()));
    }

    #[tokio::test]
    async fn a_failed_join_sends_leave_and_leaves_no_voice_state() {
        let app = make_test_app_without_audio();
        *app.state::<AppState>().test_audio.lock().unwrap() = crate::state::TestAudio::Fail;
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;

        let a = ChannelId::new();
        let (result, ()) = tokio::join!(join_voice_channel(app.state::<AppState>(), a.to_string()), async {
            assert_eq!(side.accept_join().await, a);
            match side.next(5).await {
                ClientMessage::LeaveChannel(m) => assert_eq!(m.channel_id, a),
                other => panic!("a failed join must send LeaveChannel, got {other:?}"),
            }
        });
        let err = result.expect_err("the audio failure must surface");
        assert!(err.contains("sesión de voz"), "{err}");
        assert_no_voice_state(&app.state::<AppState>()).await;
    }

    #[tokio::test]
    async fn a_join_fails_promptly_when_the_node_closes_the_connection() {
        let app = make_test_app_without_audio();
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;

        let started = std::time::Instant::now();
        let (result, ()) = tokio::join!(join_voice_channel(app.state::<AppState>(), ChannelId::new().to_string()), async {
            assert!(matches!(side.next(5).await, ClientMessage::JoinChannel(_)));
            side.conn.close(0u32.into(), b"node_shutdown");
        });
        assert!(result.is_err(), "the join must fail");
        assert!(started.elapsed() < Duration::from_secs(2), "must fail promptly, not at JOIN_TIMEOUT");
        assert_no_voice_state(&app.state::<AppState>()).await;
    }

    #[tokio::test]
    async fn concurrent_joins_are_serialized() {
        let app = make_test_app_without_audio();
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;

        let (a, b) = (ChannelId::new(), ChannelId::new());
        let (ra, rb, ()) = tokio::join!(
            join_voice_channel(app.state::<AppState>(), a.to_string()),
            join_voice_channel(app.state::<AppState>(), b.to_string()),
            async {
                let first = match side.next(5).await {
                    ClientMessage::JoinChannel(m) => m.channel_id,
                    other => panic!("expected JoinChannel, got {other:?}"),
                };
                assert!(side.silent_for(300).await, "the second join must wait for the first");
                side.reply_joined(first).await;
                match side.next(5).await {
                    ClientMessage::LeaveChannel(m) => assert_eq!(m.channel_id, first),
                    other => panic!("expected LeaveChannel(first), got {other:?}"),
                }
                let second = side.accept_join().await;
                assert_ne!(first, second);
            }
        );
        ra.expect("first join");
        rb.expect("second join");
        assert!(app.state::<AppState>().voice_session.lock().await.is_some());
    }

    #[tokio::test]
    async fn leave_clears_state_even_when_stopping_fails_and_the_node_is_unreachable() {
        let app = make_test_app_without_audio();
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        join(&app, &mut side, ChannelId::new()).await;
        let state = app.state::<AppState>();

        let probe = voice_probe(&state).await;
        probe.send_task.abort(); // stop() will report a JoinError
        *state.quic_send.lock().await = None; // the node is unreachable

        let err = leave_voice_channel(app.state::<AppState>()).await.expect_err("the stop error must surface");
        assert!(err.contains("deteniendo"), "{err}");
        assert!(probe.stopped());
        assert_no_voice_state(&state).await;
    }

    /// PRESERVE: a plain leave tells the node and clears everything.
    #[tokio::test]
    async fn leave_tells_the_node_and_clears_state() {
        let app = make_test_app_without_audio();
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        let a = ChannelId::new();
        join(&app, &mut side, a).await;
        let probe = voice_probe(&app.state::<AppState>()).await;

        leave_voice_channel(app.state::<AppState>()).await.expect("leave");
        match side.next(5).await {
            ClientMessage::LeaveChannel(m) => assert_eq!(m.channel_id, a),
            other => panic!("expected LeaveChannel, got {other:?}"),
        }
        assert!(probe.stopped());
        assert_no_voice_state(&app.state::<AppState>()).await;
    }

    /// `voice://joined` payloads (their channel ids) the web UI receives.
    fn joined_events(app: &tauri::App<tauri::test::MockRuntime>) -> Arc<std::sync::Mutex<Vec<ChannelId>>> {
        use tauri::Listener;
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = events.clone();
        app.listen("voice://joined", move |event| {
            let payload: crate::commands::connection::VoiceJoinedEvent = serde_json::from_str(event.payload()).unwrap();
            sink.lock().unwrap().push(payload.channel_id);
        });
        events
    }

    /// T9/A1: a join that timed out tells the node it left (so the node does
    /// not keep us in a channel we gave up on). The node's late reply then
    /// emits nothing and leaves no voice state, and a late reply for that
    /// channel does not resolve the next join for another one.
    #[tokio::test]
    async fn a_late_joined_channel_is_ignored_and_does_not_resolve_the_next_join() {
        use entropy_protocol::voice_bind::BindServer;
        let app = make_test_app_without_audio();
        let events = joined_events(&app);
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        let state = app.state::<AppState>();
        let (x, y) = (ChannelId::new(), ChannelId::new());

        let (result, ()) = tokio::join!(join_voice_channel(app.state::<AppState>(), x.to_string()), async {
            match side.next(5).await {
                ClientMessage::JoinChannel(m) => assert_eq!(m.channel_id, x),
                other => panic!("expected JoinChannel(X), got {other:?}"),
            }
            // No reply: the join times out and tells the node it left X.
            match side.next(8).await {
                ClientMessage::LeaveChannel(m) => assert_eq!(m.channel_id, x, "the node must be told we left X"),
                other => panic!("expected LeaveChannel(X), got {other:?}"),
            }
        });
        assert!(result.expect_err("the join must time out").contains("tiempo"));

        side.reply_joined(x).await; // the node's late reply
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(events.lock().unwrap().is_empty(), "a late JoinedChannel must not emit voice://joined");
        assert_no_voice_state(&state).await;

        let (stale_key, key) = (VoiceBindKey::generate(), VoiceBindKey::generate());
        let (result, ()) = tokio::join!(join_voice_channel(app.state::<AppState>(), y.to_string()), async {
            match side.next(5).await {
                ClientMessage::JoinChannel(m) => assert_eq!(m.channel_id, y),
                other => panic!("expected JoinChannel(Y), got {other:?}"),
            }
            side.reply_joined_with_key(x, stale_key.clone()).await; // another late reply for X
            tokio::time::sleep(Duration::from_millis(200)).await;
            side.reply_joined_with_key(y, key.clone()).await;
        });
        assert_eq!(result.expect("join Y").id, y.to_string());
        assert_eq!(state.voice_session.lock().await.as_ref().map(|s| s.channel_id), Some(y));
        let (user, tag, from) = next_bind_request(&udp, y).await;
        let now = std::time::Instant::now();
        assert!(BindServer::new(key, y, user).on_request(&tag, from, now).is_some(), "binds with Y's key");
        assert!(BindServer::new(stale_key, y, user).on_request(&tag, from, now).is_none(), "never with X's late key");
        assert!(crate::test_support::eventually(|| events.lock().unwrap().len() == 1).await);
        assert_eq!(*events.lock().unwrap(), vec![y], "only Y's own reply reaches the UI");
    }

    /// T8/S8: every join is a new `E2eChannel`. The Offers of two consecutive
    /// joins of the same channel carry different nonces, each the nonce of the
    /// instance installed in `state.e2e` for that join.
    #[tokio::test]
    async fn offers_of_consecutive_joins_carry_different_nonces_from_the_installed_channel() {
        use entropy_protocol::e2e::{JoinNonce, KeyExchangePayload};
        fn nonce_in(payload: &str) -> JoinNonce {
            match KeyExchangePayload::decode(payload).unwrap() {
                KeyExchangePayload::Identity { nonce, .. } => nonce,
                other => panic!("expected Identity, got {other:?}"),
            }
        }
        let app = make_test_app_without_audio();
        let state = app.state::<AppState>();
        let mine = state.auth.read().await.clone().unwrap();
        let peer = crate::test_support::fake_auth_session();
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        let channel = ChannelId::new();

        let mut nonces = Vec::new();
        for round in 0..2 {
            let (joined, offer) = tokio::join!(join_voice_channel(app.state::<AppState>(), channel.to_string()), async {
                if round == 1 {
                    assert!(matches!(side.next(5).await, ClientMessage::LeaveChannel(_)));
                }
                assert!(matches!(side.next(5).await, ClientMessage::JoinChannel(_)));
                let reply = ServerMessage::JoinedChannel(JoinedChannelMessage {
                    channel_id: channel,
                    channel_type: ChannelType::Voice,
                    existing_participants: vec![UserInfo { user_id: peer.user_id, username: "peer".into() }],
                    voice_bind_key: VoiceBindKey::generate(),
                });
                crate::test_support::send_framed(&mut side.send, &reply).await;
                side.next(5).await
            });
            joined.expect("join");
            let ClientMessage::KeyExchange(offer) = offer else { panic!("expected the Offer, got {offer:?}") };
            assert_eq!(offer.exchange_type, entropy_protocol::messages::KeyExchangeType::Offer);
            let installed = state.e2e.lock().unwrap().as_ref().map(|c| nonce_in(&c.identity_payload(&mine.identity_token)));
            assert_eq!(Some(nonce_in(&offer.payload)), installed, "built from the instance installed for this join");
            nonces.push(nonce_in(&offer.payload));
        }
        assert_ne!(nonces[0], nonces[1], "each join has its own nonce");
    }

    /// Next bind request for `channel` that reaches the fake node's UDP socket.
    async fn next_bind_request(udp: &tokio::net::UdpSocket, channel: ChannelId) -> (UserId, [u8; 32], std::net::SocketAddr) {
        use entropy_protocol::voice_bind::BindDatagram;
        let mut buf = [0u8; 2048];
        loop {
            let (n, from) = tokio::time::timeout(Duration::from_secs(2), udp.recv_from(&mut buf))
                .await
                .expect("the voice session must send a bind request")
                .unwrap();
            if let Ok(BindDatagram::Request { channel_id, user_id, tag }) = BindDatagram::parse(&buf[..n]) {
                if channel_id == channel {
                    return (user_id, tag, from);
                }
            }
        }
    }

    /// S7: each join brings a new key, and the new voice session binds with it.
    #[tokio::test]
    async fn a_session_from_a_second_join_binds_with_the_new_key() {
        use entropy_protocol::voice_bind::BindServer;
        let app = make_test_app_without_audio();
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        let (a, b) = (ChannelId::new(), ChannelId::new());
        let (first_key, second_key) = (VoiceBindKey::generate(), VoiceBindKey::generate());

        let (result, ()) = tokio::join!(join_voice_channel(app.state::<AppState>(), a.to_string()), async {
            match side.next(5).await {
                ClientMessage::JoinChannel(m) => assert_eq!(m.channel_id, a),
                other => panic!("expected JoinChannel, got {other:?}"),
            }
            side.reply_joined_with_key(a, first_key.clone()).await;
        });
        result.expect("first join");
        let (user, tag, from) = next_bind_request(&udp, a).await;
        let now = std::time::Instant::now();
        assert!(BindServer::new(first_key.clone(), a, user).on_request(&tag, from, now).is_some());

        let (result, ()) = tokio::join!(join_voice_channel(app.state::<AppState>(), b.to_string()), async {
            assert!(matches!(side.next(5).await, ClientMessage::LeaveChannel(_)));
            match side.next(5).await {
                ClientMessage::JoinChannel(m) => assert_eq!(m.channel_id, b),
                other => panic!("expected JoinChannel, got {other:?}"),
            }
            side.reply_joined_with_key(b, second_key.clone()).await;
        });
        result.expect("second join");
        let (user, tag, from) = next_bind_request(&udp, b).await;
        assert!(
            BindServer::new(second_key, b, user).on_request(&tag, from, now).is_some(),
            "the new session binds with the new key"
        );
        assert!(BindServer::new(first_key, b, user).on_request(&tag, from, now).is_none(), "never with the old key");
    }

    /// Integration checks against a real `entropy-node` (not run by default).
    /// Start a node on loopback whose `auth.bff_public_key` is the test BFF
    /// key (`test_support::fake_auth_session`) and whose `owner_user_id` is
    /// `ENTROPY_IT_OWNER`, then run with `--ignored` and
    /// `ENTROPY_IT_QUIC`, `ENTROPY_IT_UDP`, `ENTROPY_IT_OWNER` set. The owner
    /// creates a voice channel over its own connection; returns the node's
    /// QUIC and UDP ports and the channel.
    async fn real_node_channel() -> (u16, u16, ChannelId) {
        use entropy_protocol::messages::CreateChannelMessage;
        fn env<T: std::str::FromStr>(name: &str) -> T {
            let bff_key = entropy_protocol::auth::encode_verifying_key(&crate::test_support::fake_auth_session().bff_key);
            std::env::var(name)
                .unwrap_or_else(|_| panic!("{name} is not set; the node needs auth.bff_public_key = {bff_key}"))
                .parse()
                .ok()
                .expect(name)
        }
        let (quic, udp): (u16, u16) = (env("ENTROPY_IT_QUIC"), env("ENTROPY_IT_UDP"));
        let owner = crate::test_support::auth_session_for(env("ENTROPY_IT_OWNER"));
        // One owner connection at a time: the node closes a user's previous one.
        static OWNER_CONNECTION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _one_at_a_time = OWNER_CONNECTION.lock().await;

        let conn = quic_client::connect("127.0.0.1", quic, None).await.expect("QUIC to the node");
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        let hello = ClientMessage::Hello(entropy_protocol::messages::HelloMessage {
            user_id: owner.user_id,
            protocol_version: entropy_protocol::constants::PROTOCOL_VERSION,
            session_token: owner.session_token.clone(),
        });
        quic_client::send_framed(&mut send, &hello).await.unwrap();
        let reply: ServerMessage = serde_json::from_slice(&quic_client::recv_framed(&mut recv).await.unwrap()).unwrap();
        assert!(matches!(reply, ServerMessage::Welcome(_)), "{reply:?}");
        let create = ClientMessage::CreateChannel(CreateChannelMessage { name: "it-voice".into(), channel_type: ChannelType::Voice });
        quic_client::send_framed(&mut send, &create).await.unwrap();
        let channel = match serde_json::from_slice(&quic_client::recv_framed(&mut recv).await.unwrap()).unwrap() {
            ServerMessage::ChannelCreated(m) => m.channel.channel_id,
            other => panic!("expected ChannelCreated, got {other:?}"),
        };
        conn.close(0u32.into(), b"done");
        (quic, udp, channel)
    }

    /// Polls `cond` (async) for up to five seconds.
    async fn within_5s<F: std::future::Future<Output = bool>>(mut cond: impl FnMut() -> F) -> bool {
        for _ in 0..100 {
            if cond().await {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    async fn is_bound(app: &tauri::App<tauri::test::MockRuntime>) -> bool {
        app.state::<AppState>().voice_session.lock().await.as_ref().is_some_and(|s| s.is_bound())
    }

    /// See `real_node_channel`. Two clients join; both voice sessions must
    /// complete the UDP bind with the node.
    #[tokio::test]
    #[ignore = "needs a running entropy-node (see real_node_channel)"]
    async fn real_node_binds_the_udp_address_of_both_participants() {
        let (quic, udp, channel) = real_node_channel().await;
        let apps = [crate::test_support::make_test_app_without_audio(), crate::test_support::make_test_app_without_audio()];
        for app in &apps {
            connect_to_node(app.state::<AppState>(), app.handle().clone(), "127.0.0.1".into(), udp, quic, None)
                .await
                .expect("connect to the real node");
            join_voice_channel(app.state::<AppState>(), channel.to_string()).await.expect("join the real node's channel");
        }
        for (i, app) in apps.iter().enumerate() {
            assert!(within_5s(|| is_bound(app)).await, "client {i} must complete the UDP bind with the real node");
        }
    }

    /// See `real_node_channel`. T8/S8 end to end through the real node: two
    /// clients with the whole voice pipeline (Opus, E2E, bind; test rings
    /// instead of audio hardware) hear each other; one leaves and joins again
    /// and they hear each other again; a packet sealed before the rejoin is
    /// refused, both directly and when it arrives through the node.
    #[tokio::test]
    #[ignore = "needs a running entropy-node (see real_node_channel)"]
    async fn real_node_voice_flows_again_after_a_rejoin_and_refuses_a_packet_from_before() {
        use crate::voice::session::TestRings;
        use crate::voice::udp_client::{open_packet, seal_frame, Incoming};
        use ringbuf::traits::{Consumer, Observer, Producer};

        const FRAME: usize = crate::voice::codec::FRAME_SAMPLES;
        let tone: Vec<f32> = (0..FRAME).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();

        /// Samples `listener` plays while `speaker` talks for about a second.
        async fn heard(speaker: &mut TestRings, listener: &mut TestRings, tone: &[f32]) -> usize {
            let mut sink = vec![0.0f32; 10 * FRAME];
            listener.speakers.pop_slice(&mut sink);
            let mut total = 0;
            for _ in 0..50 {
                if speaker.microphone.vacant_len() >= FRAME {
                    speaker.microphone.push_slice(tone);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
                total += listener.speakers.pop_slice(&mut sink);
            }
            total
        }
        async fn ready(app: &tauri::App<tauri::test::MockRuntime>, peer: UserId) -> bool {
            let keyed = app.state::<AppState>().e2e.lock().unwrap().as_ref().is_some_and(|c| c.has_sender_key_from(peer));
            keyed && is_bound(app).await
        }
        fn rings(app: &tauri::App<tauri::test::MockRuntime>) -> TestRings {
            app.state::<AppState>().test_rings.lock().unwrap().take().expect("rings of the new session")
        }
        fn id(app: &tauri::App<tauri::test::MockRuntime>) -> UserId {
            app.state::<AppState>().auth.try_read().unwrap().as_ref().unwrap().user_id
        }

        let (quic, udp, channel) = real_node_channel().await;
        let (a, b) = (crate::test_support::make_test_app(), crate::test_support::make_test_app());
        for app in [&a, &b] {
            *app.state::<AppState>().test_audio.lock().unwrap() = crate::state::TestAudio::Rings;
            connect_to_node(app.state::<AppState>(), app.handle().clone(), "127.0.0.1".into(), udp, quic, None)
                .await
                .expect("connect to the real node");
        }
        let (a_id, b_id) = (id(&a), id(&b));
        join_voice_channel(a.state::<AppState>(), channel.to_string()).await.expect("A joins");
        let mut a_rings = rings(&a);
        join_voice_channel(b.state::<AppState>(), channel.to_string()).await.expect("B joins");
        let mut b_rings = rings(&b);
        assert!(within_5s(|| ready(&a, b_id)).await, "A is bound and has B's key");
        assert!(within_5s(|| ready(&b, a_id)).await, "B is bound and has A's key");
        assert!(heard(&mut a_rings, &mut b_rings, &tone).await > 0, "B hears A");
        assert!(heard(&mut b_rings, &mut a_rings, &tone).await > 0, "A hears B");

        // Two packets sealed with A's key of this join; B opens the first, so
        // the key is valid, and the second is kept as a recording.
        let mut encoder = crate::voice::codec::VoiceEncoder::new(200).unwrap();
        let opus = encoder.encode(&tone.clone().try_into().unwrap()).unwrap().to_vec();
        let (first, recorded) = {
            let a_state = a.state::<AppState>();
            (
                seal_frame(&a_state.e2e, channel, a_id, 3_000_000_000, &opus).unwrap(),
                seal_frame(&a_state.e2e, channel, a_id, 3_000_000_001, &opus).unwrap(),
            )
        };
        assert_eq!(open_packet(&b.state::<AppState>().e2e, &first, b_id), Incoming::Frame { sender: a_id, opus: opus.clone() });

        // A leaves and joins the same channel again.
        leave_voice_channel(a.state::<AppState>()).await.expect("A leaves");
        join_voice_channel(a.state::<AppState>(), channel.to_string()).await.expect("A joins again");
        let mut a_rings = rings(&a);
        assert!(within_5s(|| ready(&a, b_id)).await, "A is bound again and has B's new key");
        assert!(within_5s(|| ready(&b, a_id)).await, "B has A's new key");
        assert!(heard(&mut a_rings, &mut b_rings, &tone).await > 0, "B hears A again");
        assert!(heard(&mut b_rings, &mut a_rings, &tone).await > 0, "A hears B again");

        // The recording does not open at B...
        assert_eq!(open_packet(&b.state::<AppState>().e2e, &recorded, b_id), Incoming::Dropped("no se pudo descifrar"));
        // ...nor when it arrives through the node from A's bound address. A
        // fresh packet of A's new join, sent the same way, is played: the
        // node does forward that route.
        a.state::<AppState>().mic_muted.store(true, std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut sink = vec![0.0f32; 10 * FRAME];
        b_rings.speakers.pop_slice(&mut sink);
        let fresh = seal_frame(&a.state::<AppState>().e2e, channel, a_id, 3_000_000_000, &opus).unwrap();
        let send_from_a = |datagram: Vec<u8>| {
            let a = &a;
            async move {
                a.state::<AppState>().voice_session.lock().await.as_ref().unwrap().send_raw(&datagram).await.unwrap();
            }
        };
        send_from_a(fresh).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(b_rings.speakers.pop_slice(&mut sink) > 0, "a fresh packet through the node is played");
        for _ in 0..3 {
            send_from_a(recorded.clone()).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(b_rings.speakers.pop_slice(&mut sink), 0, "the packet from before the rejoin is refused");
    }

    /// S5: a channel peer only ever receives the identity token, both when we
    /// offer (joining) and when we answer (somebody else joins).
    #[tokio::test]
    async fn peers_receive_the_identity_token_and_never_the_session_token() {
        use crate::test_support::{connect, make_test_app_without_audio, recv_framed, send_framed, FakeNode};
        use entropy_protocol::e2e::KeyExchangePayload;
        use entropy_protocol::messages::{KeyExchangeMessage, KeyExchangeType};

        fn identity_token_in(msg: ClientMessage, expected: KeyExchangeType) -> String {
            let ClientMessage::KeyExchange(kex) = msg else { panic!("expected KeyExchange, got {msg:?}") };
            assert_eq!(kex.exchange_type, expected);
            match KeyExchangePayload::decode(&kex.payload).unwrap() {
                KeyExchangePayload::Identity { token, .. } => token,
                other => panic!("expected Identity, got {other:?}"),
            }
        }

        let app = make_test_app_without_audio();
        let mine = app.state::<AppState>().auth.read().await.clone().unwrap();
        // Same test BFF key, another user.
        let peer = crate::test_support::fake_auth_session();
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        let channel = ChannelId::new();

        let (joined, _) = tokio::join!(join_voice_channel(app.state::<AppState>(), channel.to_string()), async {
            assert!(matches!(side.next(5).await, ClientMessage::JoinChannel(_)));
            let reply = ServerMessage::JoinedChannel(JoinedChannelMessage {
                channel_id: channel,
                channel_type: ChannelType::Voice,
                existing_participants: vec![UserInfo { user_id: peer.user_id, username: "peer".into() }],
                voice_bind_key: entropy_protocol::voice_bind::VoiceBindKey::generate(),
            });
            send_framed(&mut side.send, &reply).await;
        });
        joined.expect("join");
        assert_eq!(identity_token_in(side.next(5).await, KeyExchangeType::Offer), mine.identity_token);

        let offer = ServerMessage::KeyExchangeRelay(KeyExchangeMessage {
            target_user_id: mine.user_id,
            sender_user_id: Some(peer.user_id),
            channel_id: channel,
            exchange_type: KeyExchangeType::Offer,
            payload: E2eChannel::new(peer.identity.clone(), peer.user_id, channel, peer.bff_key)
                .identity_payload(&peer.identity_token),
        });
        send_framed(&mut side.send, &offer).await;
        let answer: ClientMessage = tokio::time::timeout(Duration::from_secs(5), recv_framed(&mut side.recv))
            .await
            .expect("the client must answer the offer");
        assert_eq!(identity_token_in(answer, KeyExchangeType::Answer), mine.identity_token);
        assert_ne!(mine.identity_token, mine.session_token);
    }
}
