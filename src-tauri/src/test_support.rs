//! Test-only helpers shared by `commands::connection` and `commands::
//! channels` integration tests (Phase 3, S3, tasks 3.4-3.8). Not compiled
//! into production builds — declared `#[cfg(test)]` in `lib.rs`.
//!
//! `FakeNode` is a REAL local QUIC server bound to `127.0.0.1:0`, mirroring
//! `entropy-node`'s `signaling/quic_server.rs` self-signed-cert setup
//! (rcgen + rustls 0.23 + quinn 0.11) so `quic_client.rs`'s `NoVerifier`
//! accepts it — exactly the "local two-process loopback against a running
//! node" runtime harness named in tasks.md's Suggested Work Units for PR3.
//! No mocking of the QUIC/TLS handshake itself: this is a real connection
//! over real loopback sockets, only the "node" behavior on the other end is
//! scripted by the test.

use std::sync::Arc;

use sha2::Digest;
use quinn::{Connection, Endpoint, RecvStream, SendStream, ServerConfig};

const ALPN_ENTROPY: &[u8] = b"entropy-signaling/0.1";

pub struct FakeNode {
    endpoint: Endpoint,
    pub addr: std::net::SocketAddr,
    /// Lowercase hex SHA-256 of the DER cert this node presents (what the
    /// BFF publishes as `tls_cert_sha256`).
    pub cert_sha256: String,
}

impl FakeNode {
    /// Binds a real local QUIC endpoint with a fresh self-signed cert.
    pub async fn bind() -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();

        let certified_key = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("self-signed cert generation must succeed");
        let cert_der = certified_key.cert.der().to_vec();
        let cert_sha256: String = sha2::Sha256::digest(&cert_der)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let key_der = certified_key.key_pair.serialize_der();

        let cert_chain = vec![rustls::pki_types::CertificateDer::from(cert_der)];
        let private_key = rustls::pki_types::PrivateKeyDer::try_from(key_der)
            .expect("private key must parse");

        let mut tls_config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(cert_chain, private_key)
            .expect("rustls ServerConfig must build");
        tls_config.alpn_protocols = vec![ALPN_ENTROPY.to_vec()];

        let quic_server_config = quinn::crypto::rustls::QuicServerConfig::try_from(tls_config)
            .expect("QuicServerConfig conversion must succeed");
        let server_config = ServerConfig::with_crypto(Arc::new(quic_server_config));

        let endpoint = Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap())
            .expect("binding the fake node QUIC endpoint must succeed");
        let addr = endpoint.local_addr().expect("local_addr must succeed");

        Self { endpoint, addr, cert_sha256 }
    }

    /// Accepts exactly one incoming connection and its first bidirectional
    /// stream — mirrors what `connect_to_node` opens against a real node.
    pub async fn accept_bi(&self) -> (Connection, SendStream, RecvStream) {
        let connecting = self
            .endpoint
            .accept()
            .await
            .expect("must receive an incoming connection attempt");
        let connection = connecting.await.expect("QUIC handshake must complete");
        let (send, recv) = connection
            .accept_bi()
            .await
            .expect("client must open a bidirectional stream");
        (connection, send, recv)
    }
}

/// Same `[u32 BE length][JSON]` framing as `quic_client.rs`, reimplemented
/// here (not imported) so the fake node genuinely exercises the wire format
/// independently rather than trusting the client's own encoder.
pub async fn send_framed<T: serde::Serialize>(send: &mut SendStream, msg: &T) {
    let bytes = serde_json::to_vec(msg).expect("serialize must succeed");
    let len = u32::try_from(bytes.len()).expect("message must fit in a u32 length prefix");
    send.write_all(&len.to_be_bytes())
        .await
        .expect("writing the length prefix must succeed");
    send.write_all(&bytes)
        .await
        .expect("writing the payload must succeed");
}

pub async fn recv_framed<T: serde::de::DeserializeOwned>(recv: &mut RecvStream) -> T {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf)
        .await
        .expect("reading the length prefix must succeed");
    let len = u32::from_be_bytes(len_buf) as usize;
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf)
        .await
        .expect("reading the payload must succeed");
    serde_json::from_slice(&buf).expect("deserializing the message must succeed")
}

/// A mock Tauri app with `AppState` managed, built without a real webview
/// (`tauri::test::mock_app`). Needed because `connect_to_node` now takes a
/// generic `AppHandle<R>` (design.md D9) — commands stay callable directly
/// as plain async fns, but they still need a real `State`/`AppHandle` pair,
/// which only a (mock or real) `tauri::App` can hand out.
///
/// The app starts with a logged-in session (`fake_auth_session`), because
/// `connect_to_node` requires one; the fake nodes in these tests do not
/// verify tokens.
pub fn make_test_app() -> tauri::App<tauri::test::MockRuntime> {
    let state = crate::state::AppState::new("http://localhost:0".to_string());
    *state.auth.try_write().expect("fresh lock") = Some(fake_auth_session());
    tauri::test::mock_builder()
        .manage(state)
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("mock tauri app must build")
}

/// A session as `login` would build it, signed by a test BFF key.
pub fn fake_auth_session() -> crate::commands::auth::AuthSession {
    auth_session_for(entropy_protocol::types::UserId::new())
}

/// Like `fake_auth_session`, for a given user (the real-node check needs the
/// node's configured owner).
pub fn auth_session_for(user_id: entropy_protocol::types::UserId) -> crate::commands::auth::AuthSession {
    use entropy_protocol::{auth, e2e::E2eIdentity};
    let key = auth::signing_key_from_secret("secreto-del-bff-de-pruebas-del-cliente-32").unwrap();
    let identity = E2eIdentity::generate();
    let session_token = auth::sign_session_token(
        &key,
        &auth::SessionClaims { sub: user_id, username: "tester".into(), iat: 0, exp: i64::MAX },
    );
    let identity_token = auth::sign_identity_token(
        &key,
        &auth::IdentityClaims {
            sub: user_id,
            username: "tester".into(),
            e2e_pk: identity.public_key_b64(),
            iat: 0,
            exp: i64::MAX,
        },
    );
    crate::commands::auth::AuthSession {
        user_id,
        username: "tester".into(),
        session_token,
        identity_token,
        identity,
        bff_key: key.verifying_key(),
        bff_url: "http://localhost:0".into(),
    }
}

// ---------------------------------------------------------------------
// Scripted session helpers (S3 lifecycle tests): the test body drives the
// fake node's streams directly, next to the client commands.
// ---------------------------------------------------------------------

use entropy_protocol::messages::{ClientMessage, JoinedChannelMessage, ServerMessage, WelcomeMessage};
use entropy_protocol::types::{ChannelId, ChannelType, NodeId, SessionId};
use tauri::Manager;

/// The node's side of one client connection, after Hello/Welcome.
pub struct NodeSide {
    pub conn: Connection,
    pub send: SendStream,
    pub recv: RecvStream,
}

impl NodeSide {
    /// Next client message, or panics after `secs` seconds.
    pub async fn next(&mut self, secs: u64) -> ClientMessage {
        tokio::time::timeout(std::time::Duration::from_secs(secs), recv_framed(&mut self.recv))
            .await
            .expect("the client must send a message in time")
    }

    /// True if the client sends nothing for `millis`.
    pub async fn silent_for(&mut self, millis: u64) -> bool {
        let mut len_buf = [0u8; 4];
        tokio::time::timeout(
            std::time::Duration::from_millis(millis),
            self.recv.read_exact(&mut len_buf),
        )
        .await
        .is_err()
    }

    pub async fn reply_joined(&mut self, channel_id: ChannelId) {
        self.reply_joined_with_key(channel_id, entropy_protocol::voice_bind::VoiceBindKey::generate()).await;
    }

    pub async fn reply_joined_with_key(&mut self, channel_id: ChannelId, voice_bind_key: entropy_protocol::voice_bind::VoiceBindKey) {
        let joined = ServerMessage::JoinedChannel(JoinedChannelMessage {
            channel_id,
            channel_type: ChannelType::Voice,
            existing_participants: vec![],
            voice_bind_key,
        });
        send_framed(&mut self.send, &joined).await;
    }

    /// Reads the client's `JoinChannel` and answers `JoinedChannel`.
    pub async fn accept_join(&mut self) -> ChannelId {
        match self.next(5).await {
            ClientMessage::JoinChannel(m) => {
                self.reply_joined(m.channel_id).await;
                m.channel_id
            }
            other => panic!("expected JoinChannel, got {other:?}"),
        }
    }
}

impl FakeNode {
    /// Accepts one connection and answers its Hello with a Welcome.
    pub async fn handshake(&self) -> NodeSide {
        let (conn, mut send, mut recv) = self.accept_bi().await;
        let hello: ClientMessage = recv_framed(&mut recv).await;
        assert!(matches!(hello, ClientMessage::Hello(_)), "first message must be Hello");
        let welcome = ServerMessage::Welcome(WelcomeMessage {
            node_id: NodeId::new(),
            protocol_version: entropy_protocol::constants::PROTOCOL_VERSION,
            session_id: SessionId::new(),
            server_time: chrono::Utc::now(),
        });
        send_framed(&mut send, &welcome).await;
        NodeSide { conn, send, recv }
    }
}

/// A mock app whose voice sessions need no audio hardware.
pub fn make_test_app_without_audio() -> tauri::App<tauri::test::MockRuntime> {
    let app = make_test_app();
    *app.state::<crate::state::AppState>().test_audio.lock().unwrap() =
        crate::state::TestAudio::WithoutAudio;
    app
}

/// Connects `app` to `node` (UDP voice goes to `udp_port`).
pub async fn connect(app: &tauri::App<tauri::test::MockRuntime>, node: &FakeNode, udp_port: u16) -> NodeSide {
    let handle = app.handle().clone();
    let (result, side) = tokio::join!(
        crate::commands::connection::connect_to_node(
            app.state::<crate::state::AppState>(),
            handle,
            "127.0.0.1".to_string(),
            udp_port,
            node.addr.port(),
            None,
        ),
        node.handshake(),
    );
    result.expect("connect_to_node must succeed against the fake node");
    side
}

/// Joins `channel` with the node answering it.
pub async fn join(app: &tauri::App<tauri::test::MockRuntime>, side: &mut NodeSide, channel: ChannelId) {
    let (result, _) = tokio::join!(
        crate::commands::channels::join_voice_channel(
            app.state::<crate::state::AppState>(),
            channel.to_string(),
        ),
        side.accept_join(),
    );
    result.expect("join must succeed");
}

/// Everything voice- and connection-related is empty.
pub async fn assert_no_voice_state(state: &crate::state::AppState) {
    assert!(state.voice_session.lock().await.is_none(), "no voice session");
    assert!(state.e2e.lock().unwrap().is_none(), "no E2E keys");
    assert!(state.current_voice_channel.read().await.is_none(), "no current voice channel");
    assert!(state.pending_join.lock().await.is_none(), "no pending join");
}

pub async fn assert_no_connection_state(state: &crate::state::AppState) {
    assert_no_voice_state(state).await;
    assert!(state.quic_connection.lock().await.is_none(), "no QUIC connection");
    assert!(state.quic_send.lock().await.is_none(), "no signaling stream");
    assert!(state.current_connection.read().await.is_none(), "no connection metadata");
    assert!(state.self_user_id.read().await.is_none(), "no self user id");
}

/// Polls `cond` for up to two seconds.
pub async fn eventually(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..200 {
        if cond() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    cond()
}
