use serde::{Deserialize, Serialize};
use tauri::State;
use crate::state::AppState;

/// Respuesta exacta que devuelve el BFF en GET /servers
#[derive(Debug, Deserialize)]
struct BffConnectionInfo {
    node_id: String,
    address: String,
    voice_port: u16,
    signaling_port: u16,
    region: String,
    node_type: String,
    status: String,
    load_percent: u8,
    estimated_latency_ms: Option<u32>,
    /// SHA-256 (hex) del certificado QUIC del nodo; ausente en nodos antiguos.
    #[serde(default)]
    tls_cert_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub id: String,
    pub name: String,
    pub region: String,
    pub player_count: u32,
    pub max_players: u32,
    pub ping_ms: u32,
    pub server_type: String,
    pub ip: String,
    pub port_udp: u16,
    pub port_quic: u16,
    pub tls_cert_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelPreview {
    pub id: String,
    pub name: String,
    pub unread_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceChannelPreview {
    pub id: String,
    pub name: String,
    pub participants: Vec<String>,
    pub bitrate_kbps: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerDetails {
    pub info: ServerInfo,
    pub channels_text: Vec<ChannelPreview>,
    pub channels_voice: Vec<VoiceChannelPreview>,
}

fn map_bff_servers(nodes: Vec<BffConnectionInfo>) -> Vec<ServerInfo> {
    nodes
        .into_iter()
        .map(|n| ServerInfo {
            id: n.node_id.clone(),
            name: format!("{} — {}", n.node_type, n.region),
            region: n.region,
            player_count: n.load_percent as u32,
            max_players: 100,
            ping_ms: n.estimated_latency_ms.unwrap_or(0),
            server_type: n.node_type,
            ip: n.address,
            port_udp: n.voice_port,
            port_quic: n.signaling_port,
            tls_cert_sha256: n.tls_cert_sha256,
        })
        .collect()
}

/// Obtiene la lista de servidores disponibles desde el BFF.
#[tauri::command]
pub async fn fetch_server_list(
    state: State<'_, AppState>,
) -> Result<Vec<ServerInfo>, String> {
    // Mismo BFF con el que se inició sesión; si no hay sesión, el configurado.
    let bff_url = match state.auth.read().await.as_ref() {
        Some(session) => session.bff_url.clone(),
        None => state.bff_url.clone(),
    };
    let bff_url = crate::transport_policy::validate_bff_url(&bff_url)?;
    let url = format!("{bff_url}/servers");
    tracing::info!("Fetching server list from BFF: {}", url);

    let response = crate::transport_policy::http_client()
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {e}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!("BFF returned {status}: {body}"));
    }

    let nodes: Vec<BffConnectionInfo> = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse BFF response: {e}"))?;

    let servers = map_bff_servers(nodes);

    Ok(servers)
}

/// Obtiene los detalles de un servidor específico, incluyendo sus canales.
#[tauri::command]
pub async fn fetch_server_details(
    state: State<'_, AppState>,
    server_id: String,
) -> Result<ServerDetails, String> {
    tracing::info!("Fetching details for server {}", server_id);
    let _ = &state;
    Err("not implemented".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bff_entries_with_and_without_fingerprint_map_into_server_info() {
        let json = r#"[
          {"node_id":"a","address":"1.2.3.4","voice_port":7700,"signaling_port":7701,
           "region":"sa","node_type":"Public","status":"Online","load_percent":10,
           "estimated_latency_ms":5,"tls_cert_sha256":"ab12"},
          {"node_id":"b","address":"1.2.3.5","voice_port":7700,"signaling_port":7701,
           "region":"sa","node_type":"Public","status":"Online","load_percent":10,
           "estimated_latency_ms":null}
        ]"#;
        let nodes: Vec<BffConnectionInfo> = serde_json::from_str(json).unwrap();
        let servers = map_bff_servers(nodes);
        assert_eq!(servers[0].tls_cert_sha256.as_deref(), Some("ab12"));
        assert_eq!(servers[1].tls_cert_sha256, None);
        let ui = serde_json::to_value(&servers[0]).unwrap();
        assert_eq!(ui["tls_cert_sha256"], "ab12");
    }
}
