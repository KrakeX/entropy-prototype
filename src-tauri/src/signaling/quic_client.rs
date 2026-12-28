//! Cliente QUIC para conectarse al nodo Entropy de señalización.
//!
//! El nodo usa un certificado TLS self-signed (rcgen). El BFF publica el
//! SHA-256 (hex) del certificado DER de cada nodo (`tls_cert_sha256`) y el
//! cliente lo "pinnea": el handshake solo se acepta si el certificado del
//! servidor tiene exactamente esa huella Y la firma del handshake TLS se
//! verifica de verdad contra la clave de ese certificado (sin esto, un
//! atacante podría reenviar el certificado público sin poseer su clave).
//!
//! Sin huella: en producción (`Mode::Production`) se rechaza la conexión; en
//! desarrollo se acepta el certificado self-signed con un aviso en el log.
//!
//! Protocolo de framing: [u32 BE: longitud del mensaje][bytes JSON del mensaje]
//! Esto es el mismo framing que usa el servidor en entropy-node.

use std::sync::Arc;

use anyhow::{Context, Result};
use quinn::{ClientConfig, Connection, Endpoint, RecvStream, SendStream};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, SignatureScheme};
use sha2::{Digest, Sha256};

use crate::transport_policy::{current_mode, Mode};

const ALPN_ENTROPY: &[u8] = b"entropy-signaling/0.1";

// ─── Verificador TLS con pinning ─────────────────────────────────────────────

/// Normaliza una huella SHA-256 hex (acepta mayúsculas, espacios y `:`).
/// Rechaza cualquier cosa que no sean exactamente 32 bytes en hex.
fn parse_fingerprint(raw: &str) -> Result<[u8; 32]> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| *c != ':' && !c.is_whitespace())
        .collect();
    if cleaned.len() != 64 || !cleaned.chars().all(|c| c.is_ascii_hexdigit()) {
        anyhow::bail!(
            "Huella de certificado inválida: se esperaban 64 caracteres hexadecimales (SHA-256)"
        );
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&cleaned[2 * i..2 * i + 2], 16)
            .context("huella de certificado inválida")?;
    }
    Ok(out)
}

/// Verificador que acepta únicamente el certificado con la huella fijada
/// (`pin = Some`), o cualquier certificado self-signed en desarrollo
/// (`pin = None`). En ambos casos las firmas del handshake se verifican
/// con el provider de rustls contra la clave del certificado presentado.
#[derive(Debug)]
struct PinVerifier {
    pin: Option<[u8; 32]>,
    provider: Arc<CryptoProvider>,
}

impl PinVerifier {
    fn new(pin: Option<[u8; 32]>) -> Self {
        Self {
            pin,
            provider: Arc::new(rustls::crypto::ring::default_provider()),
        }
    }
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        if let Some(pin) = &self.pin {
            let actual = Sha256::digest(end_entity.as_ref());
            if actual.as_slice() != pin.as_slice() {
                return Err(TlsError::General(
                    "la huella del certificado del nodo no coincide con la publicada".into(),
                ));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Decide qué verificador usar según la huella publicada y el modo del build.
/// Una huella vacía o en blanco cuenta como ausente.
fn build_verifier(expected_sha256: Option<&str>, mode: Mode) -> Result<PinVerifier> {
    match expected_sha256.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Ok(PinVerifier::new(Some(parse_fingerprint(raw)?))),
        None => match mode {
            Mode::Production => anyhow::bail!(
                "Conexión rechazada: el nodo no publicó la huella de su certificado"
            ),
            Mode::Development => {
                tracing::warn!(
                    "nodo sin huella de certificado: aceptando certificado self-signed (solo desarrollo)"
                );
                Ok(PinVerifier::new(None))
            }
        },
    }
}

// ─── Conexión ────────────────────────────────────────────────────────────────

/// Establece una conexión QUIC al nodo de señalización Entropy.
///
/// `expected_sha256` es la huella SHA-256 (hex) del certificado del nodo
/// publicada por el BFF. Retorna la `Connection` de quinn lista para abrir
/// streams bidireccionales. El handshake Hello/Welcome se realiza en
/// `connect_to_node` una vez que se tenga la conexión.
pub async fn connect(ip: &str, port: u16, expected_sha256: Option<&str>) -> Result<Connection> {
    connect_with_mode(ip, port, expected_sha256, current_mode()).await
}

async fn connect_with_mode(
    ip: &str,
    port: u16,
    expected_sha256: Option<&str>,
    mode: Mode,
) -> Result<Connection> {
    let verifier = build_verifier(expected_sha256, mode)?;

    // Instalar ring como crypto provider (falla silenciosamente si ya está instalado)
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut tls_config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();

    tls_config.alpn_protocols = vec![ALPN_ENTROPY.to_vec()];

    let quic_client_config = quinn::crypto::rustls::QuicClientConfig::try_from(tls_config)
        .context("error convirtiendo rustls config a QuicClientConfig")?;

    let client_config = ClientConfig::new(Arc::new(quic_client_config));

    // Endpoint local en un puerto efímero
    let mut endpoint = Endpoint::client("0.0.0.0:0".parse()?)
        .context("error creando endpoint QUIC local")?;
    endpoint.set_default_client_config(client_config);

    let server_addr: std::net::SocketAddr = format!("{ip}:{port}")
        .parse()
        .with_context(|| format!("dirección de nodo inválida: {ip}:{port}"))?;

    // El server_name es solo para SNI — la identidad se fija por huella.
    let connection = endpoint
        .connect(server_addr, "entropy-node")
        .context("error iniciando conexión QUIC")?
        .await
        .context("error completando handshake QUIC (¿está el nodo corriendo?)")?;

    tracing::info!(
        remote = %connection.remote_address(),
        "conexión QUIC establecida con el nodo"
    );

    Ok(connection)
}

// ─── Framing ─────────────────────────────────────────────────────────────────

/// Envía un mensaje serializable con framing [u32 BE longitud][JSON] al stream.
pub async fn send_framed<T: serde::Serialize>(send: &mut SendStream, msg: &T) -> Result<()> {
    let bytes = serde_json::to_vec(msg).context("error serializando mensaje")?;
    let len = u32::try_from(bytes.len()).context("mensaje demasiado grande")?;

    send.write_all(&len.to_be_bytes())
        .await
        .context("error enviando longitud del mensaje")?;

    send.write_all(&bytes)
        .await
        .context("error enviando payload del mensaje")?;

    Ok(())
}

/// Lee un mensaje con framing [u32 BE longitud][JSON] del stream.
pub async fn recv_framed(recv: &mut RecvStream) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf)
        .await
        .context("error leyendo longitud del mensaje")?;

    let len = u32::from_be_bytes(len_buf) as usize;

    if len > entropy_protocol::constants::MAX_SIGNALING_MESSAGE_SIZE {
        anyhow::bail!("mensaje demasiado grande: {len} bytes");
    }

    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf)
        .await
        .context("error leyendo payload del mensaje")?;

    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::FakeNode;

    /// Keeps the node accepting so the handshake can complete (or fail).
    fn serve(node: FakeNode) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let _ = node.accept_bi().await;
        })
    }

    #[tokio::test]
    async fn correct_fingerprint_connects() {
        let node = FakeNode::bind().await;
        let (port, fp) = (node.addr.port(), node.cert_sha256.clone());
        let _h = serve(node);
        // Uppercase + colons must normalise.
        let upper = fp
            .to_uppercase()
            .as_bytes()
            .chunks(2)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join(":");
        assert!(connect("127.0.0.1", port, Some(&upper)).await.is_ok());
    }

    #[tokio::test]
    async fn wrong_fingerprint_is_refused() {
        let node = FakeNode::bind().await;
        let port = node.addr.port();
        let _h = serve(node);
        let wrong = "ab".repeat(32);
        assert!(connect("127.0.0.1", port, Some(&wrong)).await.is_err());
    }

    #[tokio::test]
    async fn malformed_fingerprint_is_refused() {
        let node = FakeNode::bind().await;
        let (port, fp) = (node.addr.port(), node.cert_sha256.clone());
        let _h = serve(node);
        for bad in ["zz", &fp[..63], &format!("{fp}00"), &"g".repeat(64)] {
            assert!(
                connect("127.0.0.1", port, Some(bad)).await.is_err(),
                "malformed fingerprint {bad:?} must be refused"
            );
        }
    }

    #[tokio::test]
    async fn no_fingerprint_refused_in_production() {
        let node = FakeNode::bind().await;
        let port = node.addr.port();
        let _h = serve(node);
        let err = connect_with_mode("127.0.0.1", port, None, Mode::Production)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no publicó la huella"));
    }

    #[tokio::test]
    async fn no_fingerprint_connects_in_development() {
        let node = FakeNode::bind().await;
        let port = node.addr.port();
        let _h = serve(node);
        assert!(connect_with_mode("127.0.0.1", port, None, Mode::Development)
            .await
            .is_ok());
    }
}

/// Ataques contra el pinning: servidores que presentan el certificado anclado
/// sin su clave privada, o que lo esconden detrás de otro certificado hoja.
#[cfg(test)]
mod pinning_attack_tests {
    use super::*;
    use rustls::server::{ClientHello, ResolvesServerCert};
    use rustls::sign::CertifiedKey;

    /// Resolver que entrega siempre la misma cadena y clave, sin validar que coincidan
    /// (rustls rechazaría la combinación si se configurara con `with_single_cert`).
    #[derive(Debug)]
    struct FixedCert(Arc<CertifiedKey>);

    impl ResolvesServerCert for FixedCert {
        fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
            Some(self.0.clone())
        }
    }

    fn self_signed() -> (Vec<u8>, Vec<u8>) {
        let ck = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        (ck.cert.der().to_vec(), ck.key_pair.serialize_der())
    }

    fn sha256_hex(der: &[u8]) -> String {
        Sha256::digest(der).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Levanta un nodo QUIC con la cadena y clave dadas y conecta exigiendo `pin`.
    async fn connect_to_rogue_node(chain: Vec<Vec<u8>>, key_der: Vec<u8>, pin: &str) -> Result<()> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let key = rustls::crypto::ring::sign::any_supported_type(
            &rustls::pki_types::PrivateKeyDer::try_from(key_der).unwrap(),
        )
        .unwrap();
        let certified = CertifiedKey::new(chain.into_iter().map(CertificateDer::from).collect(), key);
        let mut tls = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(FixedCert(Arc::new(certified))));
        tls.alpn_protocols = vec![ALPN_ENTROPY.to_vec()];
        let quic = quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap();
        let endpoint = Endpoint::server(
            quinn::ServerConfig::with_crypto(Arc::new(quic)),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let port = endpoint.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Some(incoming) = endpoint.accept().await {
                let _ = incoming.await;
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        });
        connect("127.0.0.1", port, Some(pin)).await.map(|_| ())
    }

    #[tokio::test]
    async fn genuine_node_with_its_own_key_connects() {
        let (cert, key) = self_signed();
        assert!(connect_to_rogue_node(vec![cert.clone()], key, &sha256_hex(&cert)).await.is_ok());
    }

    #[tokio::test]
    async fn pinned_cert_presented_without_its_private_key_is_refused() {
        let (pinned, _pinned_key) = self_signed();
        let (_other, other_key) = self_signed();
        let result = connect_to_rogue_node(vec![pinned.clone()], other_key, &sha256_hex(&pinned)).await;
        assert!(result.is_err(), "{result:?}");
    }

    #[tokio::test]
    async fn pinned_cert_behind_another_leaf_is_refused() {
        let (pinned, _pinned_key) = self_signed();
        let (impostor, impostor_key) = self_signed();
        let result =
            connect_to_rogue_node(vec![impostor, pinned.clone()], impostor_key, &sha256_hex(&pinned)).await;
        assert!(result.is_err(), "{result:?}");
    }
}

#[cfg(test)]
mod blank_fingerprint_tests {
    use super::*;

    #[test]
    fn blank_fingerprint_is_treated_as_missing() {
        for blank in ["", "   "] {
            assert!(build_verifier(Some(blank), Mode::Development).is_ok(), "{blank:?}");
            let err = build_verifier(Some(blank), Mode::Production).err().unwrap().to_string();
            assert!(err.contains("no publicó la huella"), "{blank:?}: {err}");
        }
    }
}
