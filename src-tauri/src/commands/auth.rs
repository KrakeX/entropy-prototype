//! Cuenta y sesión del usuario contra el BFF.
//!
//! - `register`: crea una cuenta (usuario + contraseña). Sin documentos ni biometría.
//! - `login`: genera una identidad X25519 nueva para esta sesión, la envía al BFF y
//!   recibe un token firmado que certifica `user_id`, `username` y esa clave pública.
//!   También descarga la clave pública del BFF para verificar los tokens de los demás.
//!   Si sale bien, antes de instalar la sesión nueva cierra la voz y la conexión al
//!   nodo que hubiera; si falla, no toca nada.
//! - `logout`: cierra la voz y la conexión al nodo y olvida la sesión local (el token
//!   expira solo en el BFF).
//!
//! La sesión vive en `AppState::auth`; `connect_to_node` la exige.

use ed25519_dalek::VerifyingKey;
use entropy_protocol::{auth, e2e::E2eIdentity, types::UserId};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::State;

use crate::state::AppState;

/// Sesión autenticada del usuario.
#[derive(Clone)]
pub struct AuthSession {
    pub user_id: UserId,
    pub username: String,
    /// Credencial de sesión: va SOLO en `Hello`, nunca a otro usuario.
    pub session_token: String,
    /// Certifica nuestra clave X25519 ante los demás; va en las ofertas E2E.
    pub identity_token: String,
    /// Par de claves X25519 certificado en `identity_token`.
    pub identity: E2eIdentity,
    /// Clave pública del BFF para verificar los tokens de los demás.
    pub bff_key: VerifyingKey,
    pub bff_url: String,
}

/// Lo que ve el frontend de la sesión (nunca el token ni las claves).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionInfo {
    pub user_id: String,
    pub username: String,
}

impl From<&AuthSession> for SessionInfo {
    fn from(s: &AuthSession) -> Self {
        Self { user_id: s.user_id.to_string(), username: s.username.clone() }
    }
}

fn http() -> reqwest::Client {
    crate::transport_policy::http_client()
}

/// Extrae el mensaje `{"error": "..."}` del BFF, o el código HTTP.
async fn bff_error(resp: reqwest::Response) -> String {
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    body["error"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| format!("el BFF respondió {status}"))
}

/// `POST /auth/register`.
pub async fn register_account(bff_url: &str, username: &str, password: &str) -> Result<SessionInfo, String> {
    let resp = http()
        .post(format!("{bff_url}/auth/register"))
        .json(&json!({ "username": username, "password": password }))
        .send()
        .await
        .map_err(|e| format!("No se pudo contactar al BFF: {e}"))?;
    if !resp.status().is_success() {
        return Err(bff_error(resp).await);
    }
    let body: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    Ok(SessionInfo {
        user_id: body["user_id"].as_str().unwrap_or_default().to_string(),
        username: body["username"].as_str().unwrap_or_default().to_string(),
    })
}

/// `GET /auth/public-key` + `POST /auth/login` con una identidad X25519 nueva.
pub async fn login_account(bff_url: &str, username: &str, password: &str) -> Result<AuthSession, String> {
    let client = http();

    let key_body: serde_json::Value = client
        .get(format!("{bff_url}/auth/public-key"))
        .send()
        .await
        .map_err(|e| format!("No se pudo contactar al BFF: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Respuesta inválida del BFF: {e}"))?;
    let bff_key = auth::decode_verifying_key(key_body["public_key"].as_str().unwrap_or_default())
        .map_err(|_| "El BFF no publicó una clave pública válida".to_string())?;

    let identity = E2eIdentity::generate();
    let resp = client
        .post(format!("{bff_url}/auth/login"))
        .json(&json!({
            "username": username,
            "password": password,
            "e2e_public_key": identity.public_key_b64(),
        }))
        .send()
        .await
        .map_err(|e| format!("No se pudo contactar al BFF: {e}"))?;
    if !resp.status().is_success() {
        return Err(bff_error(resp).await);
    }
    let body: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    session_from_login(&body, identity, bff_key, bff_url, chrono::Utc::now().timestamp())
}

/// Arma la sesión con la respuesta de `/auth/login`, verificando localmente lo que
/// el BFF certificó: cada token debe ser válido y de su tipo, ambos del mismo
/// usuario, y el de identidad debe llevar NUESTRA clave pública.
fn session_from_login(
    body: &serde_json::Value,
    identity: E2eIdentity,
    bff_key: VerifyingKey,
    bff_url: &str,
    now: i64,
) -> Result<AuthSession, String> {
    let token = |field: &str| body[field].as_str().unwrap_or_default().to_string();
    let session_token = token("session_token");
    let identity_token = token("identity_token");

    let session = auth::verify_session_token(&bff_key, &session_token, now)
        .map_err(|e| format!("El BFF entregó un token de sesión inválido: {e}"))?;
    let certified = auth::verify_identity_token(&bff_key, &identity_token, now)
        .map_err(|e| format!("El BFF entregó un token de identidad inválido: {e}"))?;
    if certified.sub != session.sub {
        return Err("Los tokens del BFF pertenecen a usuarios distintos".into());
    }
    if certified.e2e_pk != identity.public_key_b64() {
        return Err("El token no certifica la clave de cifrado de este dispositivo".into());
    }

    Ok(AuthSession {
        user_id: session.sub,
        username: session.username,
        session_token,
        identity_token,
        identity,
        bff_key,
        bff_url: bff_url.to_string(),
    })
}

/// URL del BFF pedida por el usuario (o la configurada), validada contra la política
/// de transporte antes de enviar cualquier credencial.
fn resolve_bff_url(state: &AppState, bff_url: Option<String>) -> Result<String, String> {
    let raw = bff_url
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| state.bff_url.clone());
    crate::transport_policy::validate_bff_url(&raw)
}

#[tauri::command]
pub async fn register(
    state: State<'_, AppState>,
    bff_url: Option<String>,
    username: String,
    password: String,
) -> Result<SessionInfo, String> {
    let url = resolve_bff_url(&state, bff_url)?;
    register_account(&url, &username, &password).await
}

#[tauri::command]
pub async fn login(
    state: State<'_, AppState>,
    bff_url: Option<String>,
    username: String,
    password: String,
) -> Result<SessionInfo, String> {
    let url = resolve_bff_url(&state, bff_url)?;
    // La petición al BFF va sin el lock del ciclo de vida; si falla, nada cambia.
    let session = login_account(&url, &username, &password).await?;
    let info = SessionInfo::from(&session);

    // Una sesión nueva cierra antes la conexión y la voz vivas: su loop de
    // recepción seguiría respondiendo con el token de identidad anterior.
    let _lifecycle = state.lifecycle.lock().await;
    if let Err(e) = crate::commands::connection::teardown_connection(&state).await {
        tracing::warn!(error = %e, "error cerrando la conexión de la sesión anterior");
    }
    tracing::info!(user_id = %session.user_id, "sesión iniciada");
    *state.auth.write().await = Some(session);
    Ok(info)
}

#[tauri::command]
pub async fn logout(state: State<'_, AppState>) -> Result<(), String> {
    let _lifecycle = state.lifecycle.lock().await;
    // Cerrar la sesión también cierra la voz y la conexión al nodo.
    let result = crate::commands::connection::teardown_connection(&state).await;
    *state.auth.write().await = None;
    result
}

#[tauri::command]
pub async fn get_session(state: State<'_, AppState>) -> Result<Option<SessionInfo>, String> {
    Ok(state.auth.read().await.as_ref().map(SessionInfo::from))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_bff_url_rejects_unencrypted_remote_bff_before_any_request() {
        let state = AppState::new("http://localhost:7800".to_string());
        let err = resolve_bff_url(&state, Some("http://bff.entropy.example".into())).unwrap_err();
        assert!(err.contains("https://"), "{err}");
    }

    #[test]
    fn resolve_bff_url_keeps_local_dev_bff_and_trims_trailing_slash() {
        let state = AppState::new("http://localhost:7800".to_string());
        assert_eq!(resolve_bff_url(&state, None).unwrap(), "http://localhost:7800");
        assert_eq!(
            resolve_bff_url(&state, Some("https://bff.entropy.example/".into())).unwrap(),
            "https://bff.entropy.example"
        );
    }

    fn login_body(sub: UserId, identity_sub: UserId, e2e_pk: String) -> (serde_json::Value, VerifyingKey) {
        let key = auth::signing_key_from_secret("secreto-del-bff-de-pruebas-del-cliente-32").unwrap();
        let session = auth::SessionClaims { sub, username: "ana".into(), iat: 0, exp: 100 };
        let identity = auth::IdentityClaims { sub: identity_sub, username: "ana".into(), e2e_pk, iat: 0, exp: 100 };
        let body = json!({
            "session_token": auth::sign_session_token(&key, &session),
            "identity_token": auth::sign_identity_token(&key, &identity),
        });
        (body, key.verifying_key())
    }

    /// S5: login keeps both credentials, each verified as its own type.
    #[test]
    fn login_keeps_both_credentials() {
        let (user, identity) = (UserId::new(), E2eIdentity::generate());
        let (body, key) = login_body(user, user, identity.public_key_b64());

        let session = session_from_login(&body, identity, key, "https://bff", 1).unwrap();

        assert_eq!(session.user_id, user);
        assert_eq!(session.session_token, body["session_token"]);
        assert_eq!(session.identity_token, body["identity_token"]);
    }

    /// S5: a BFF answer that is missing, swaps or mixes credentials is refused.
    #[test]
    fn login_refuses_missing_swapped_or_mismatched_credentials() {
        let (user, identity) = (UserId::new(), E2eIdentity::generate());
        let pk = identity.public_key_b64();
        let refused = |body: &serde_json::Value, key| {
            session_from_login(body, identity.clone(), key, "https://bff", 1).is_err()
        };
        let (body, key) = login_body(user, user, pk.clone());

        let without_identity = json!({ "session_token": body["session_token"] });
        assert!(refused(&without_identity, key), "an old BFF without identity_token");
        let swapped = json!({ "session_token": body["identity_token"], "identity_token": body["session_token"] });
        assert!(refused(&swapped, key), "swapped types");
        let (other_user, key) = login_body(user, UserId::new(), pk);
        assert!(refused(&other_user, key), "identity of another user");
        let (other_pk, key) = login_body(user, user, E2eIdentity::generate().public_key_b64());
        assert!(refused(&other_pk, key), "certifies another device's key");
    }

    /// S3: logout stops voice and clears the connection as well as the session.
    #[tokio::test]
    async fn logout_stops_voice_and_clears_connection_and_session() {
        use crate::test_support::{assert_no_connection_state, connect, join, make_test_app_without_audio, FakeNode};
        use tauri::Manager;
        let app = make_test_app_without_audio();
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        join(&app, &mut side, entropy_protocol::types::ChannelId::new()).await;
        let state = app.state::<AppState>();
        let probe = state.voice_session.lock().await.as_ref().unwrap().probe();

        logout(app.state::<AppState>()).await.expect("logout");

        assert!(probe.stopped(), "logout must stop the voice session");
        assert_no_connection_state(&state).await;
        assert!(state.auth.read().await.is_none());
        tokio::time::timeout(std::time::Duration::from_secs(2), side.conn.closed())
            .await
            .expect("logout must close the node connection");
    }

    // -----------------------------------------------------------------
    // T9/A3: a new login closes the live connection and voice.
    // -----------------------------------------------------------------

    /// A local BFF over plain HTTP on loopback (allowed in debug builds). It
    /// signs tokens for `user` with the test BFF key, or refuses the login.
    /// While answering `/auth/login` it records whether `lifecycle` was free.
    struct FakeBff {
        url: String,
        user: UserId,
        lifecycle_free_during_login: std::sync::Arc<std::sync::Mutex<Option<bool>>>,
    }

    async fn fake_bff(accept: bool, lifecycle: std::sync::Arc<tokio::sync::Mutex<()>>) -> FakeBff {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let user = UserId::new();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let seen_by_server = seen.clone();
        tokio::spawn(async move {
            let key = auth::signing_key_from_secret("secreto-del-bff-de-pruebas-del-cliente-32").unwrap();
            loop {
                let Ok((mut tcp, _)) = listener.accept().await else { return };
                let mut buf = Vec::new();
                let (head_end, content_length) = loop {
                    let mut chunk = [0u8; 4096];
                    let n = tcp.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "the client closed the request early");
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                            .unwrap_or(0);
                        break (end + 4, length);
                    }
                };
                while buf.len() < head_end + content_length {
                    let mut chunk = [0u8; 4096];
                    let n = tcp.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                }
                let request_line = String::from_utf8_lossy(&buf[..buf.iter().position(|&b| b == b'\r').unwrap()]).to_string();
                let (status, body) = if request_line.starts_with("GET /auth/public-key") {
                    ("200 OK", json!({ "public_key": auth::encode_verifying_key(&key.verifying_key()) }))
                } else if request_line.starts_with("POST /auth/login") {
                    *seen_by_server.lock().unwrap() = Some(lifecycle.try_lock().is_ok());
                    if accept {
                        let request: serde_json::Value = serde_json::from_slice(&buf[head_end..]).unwrap();
                        let session = auth::SessionClaims { sub: user, username: "nueva".into(), iat: 0, exp: i64::MAX };
                        let identity = auth::IdentityClaims {
                            sub: user,
                            username: "nueva".into(),
                            e2e_pk: request["e2e_public_key"].as_str().unwrap().to_string(),
                            iat: 0,
                            exp: i64::MAX,
                        };
                        ("200 OK", json!({
                            "session_token": auth::sign_session_token(&key, &session),
                            "identity_token": auth::sign_identity_token(&key, &identity),
                        }))
                    } else {
                        ("401 Unauthorized", json!({ "error": "credenciales inválidas" }))
                    }
                } else {
                    ("404 Not Found", json!({ "error": "no existe" }))
                };
                let body = body.to_string();
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                tcp.write_all(response.as_bytes()).await.unwrap();
                let _ = tcp.shutdown().await;
            }
        });
        FakeBff { url, user, lifecycle_free_during_login: seen }
    }

    /// T9/A3: after a successful login the previous live connection and voice
    /// are closed (the receive loop must not keep the old identity token), and
    /// only then the new session is installed. The BFF request runs without
    /// holding `lifecycle`.
    #[tokio::test]
    async fn a_successful_login_closes_the_live_connection_and_voice_and_installs_the_new_session() {
        use crate::test_support::{assert_no_connection_state, connect, join, make_test_app_without_audio, FakeNode};
        use tauri::{Listener, Manager};
        let app = make_test_app_without_audio();
        let closed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = closed.clone();
        app.listen("connection://closed", move |_| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        join(&app, &mut side, entropy_protocol::types::ChannelId::new()).await;
        let state = app.state::<AppState>();
        let probe = state.voice_session.lock().await.as_ref().unwrap().probe();
        let bff = fake_bff(true, state.lifecycle.clone()).await;

        let info = login(app.state::<AppState>(), Some(bff.url.clone()), "nueva".into(), "contraseña-larga".into())
            .await
            .expect("login");

        assert_eq!(info.user_id, bff.user.to_string());
        assert_eq!(*bff.lifecycle_free_during_login.lock().unwrap(), Some(true), "the request must not hold lifecycle");
        assert!(probe.stopped(), "the old voice session must be stopped");
        assert_no_connection_state(&state).await;
        assert_eq!(state.auth.read().await.as_ref().map(|a| a.user_id), Some(bff.user), "the new session is installed");
        match side.next(5).await {
            entropy_protocol::messages::ClientMessage::LeaveChannel(_) => {}
            other => panic!("the node must be told we left the channel, got {other:?}"),
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), side.conn.closed())
            .await
            .expect("the old node connection must be closed");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 0, "closing it ourselves is not a node close");
    }

    /// T9/A3: a failed login leaves the current session, connection and voice as they were.
    #[tokio::test]
    async fn a_failed_login_leaves_the_session_connection_and_voice_untouched() {
        use crate::test_support::{connect, join, make_test_app_without_audio, FakeNode};
        use tauri::Manager;
        let app = make_test_app_without_audio();
        let node = FakeNode::bind().await;
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut side = connect(&app, &node, udp.local_addr().unwrap().port()).await;
        let channel = entropy_protocol::types::ChannelId::new();
        join(&app, &mut side, channel).await;
        let state = app.state::<AppState>();
        let before = state.auth.read().await.as_ref().map(|a| a.user_id);
        let probe = state.voice_session.lock().await.as_ref().unwrap().probe();
        let bff = fake_bff(false, state.lifecycle.clone()).await;

        let err = login(app.state::<AppState>(), Some(bff.url.clone()), "nueva".into(), "mala".into())
            .await
            .expect_err("the BFF refused the login");

        assert_eq!(err, "credenciales inválidas");
        assert_eq!(*bff.lifecycle_free_during_login.lock().unwrap(), Some(true), "the request must not hold lifecycle");
        assert_eq!(state.auth.read().await.as_ref().map(|a| a.user_id), before, "the session is unchanged");
        assert!(!probe.stopped(), "voice keeps running");
        assert_eq!(state.voice_session.lock().await.as_ref().map(|s| s.channel_id), Some(channel));
        assert!(state.e2e.lock().unwrap().is_some(), "the channel keys stay");
        assert_eq!(state.current_voice_channel.read().await.clone(), Some(channel.to_string()));
        assert!(state.quic_connection.lock().await.is_some() && state.quic_send.lock().await.is_some());
        assert!(crate::commands::connection::get_connection_status(app.state::<AppState>()).await.unwrap().connected);
        assert!(side.silent_for(300).await, "nothing is sent to the node");
    }
}
