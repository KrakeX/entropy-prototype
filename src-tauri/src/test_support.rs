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

use quinn::{Connection, Endpoint, RecvStream, SendStream, ServerConfig};

const ALPN_ENTROPY: &[u8] = b"entropy-signaling/0.1";

pub struct FakeNode {
    endpoint: Endpoint,
    pub addr: std::net::SocketAddr,
}

impl FakeNode {
    /// Binds a real local QUIC endpoint with a fresh self-signed cert.
    pub async fn bind() -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();

        let certified_key = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("self-signed cert generation must succeed");
        let cert_der = certified_key.cert.der().to_vec();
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

        Self { endpoint, addr }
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
pub fn make_test_app() -> tauri::App<tauri::test::MockRuntime> {
    tauri::test::mock_builder()
        .manage(crate::state::AppState::new("http://localhost:0".to_string()))
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("mock tauri app must build")
}
