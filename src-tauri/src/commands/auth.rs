//! Cuenta y sesión del usuario contra el BFF.
//!
//! - `register`: crea una cuenta (usuario + contraseña). Sin documentos ni biometría.
//! - `login`: genera una identidad X25519 nueva para esta sesión, la envía al BFF y
//!   recibe un token firmado que certifica `user_id`, `username` y esa clave pública.
//!   También descarga la clave pública del BFF para verificar los tokens de los demás.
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
    /// Token firmado por el BFF; va en `Hello` y en las ofertas E2E.
    pub token: String,
    /// Par de claves X25519 certificado en el token.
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
    let token = body["session_token"].as_str().unwrap_or_default().to_string();

    // Verificar localmente lo que el BFF certificó: el token debe ser válido y llevar
    // NUESTRA clave pública. Si no, no lo usamos.
    let claims = auth::verify_token(&bff_key, &token, chrono::Utc::now().timestamp())
        .map_err(|e| format!("El BFF entregó un token inválido: {e}"))?;
    if claims.e2e_pk != identity.public_key_b64() {
        return Err("El token no certifica la clave de cifrado de este dispositivo".into());
    }

    Ok(AuthSession {
        user_id: claims.sub,
        username: claims.username,
        token,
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
    let session = login_account(&url, &username, &password).await?;
    let info = SessionInfo::from(&session);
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
}
