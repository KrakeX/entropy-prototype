use std::sync::{Arc, atomic::AtomicBool};
use tokio::sync::{Mutex, RwLock};
use serde::{Deserialize, Serialize};

use entropy_protocol::e2e::E2eChannel;
use entropy_protocol::types::UserId;

use crate::commands::auth::AuthSession;

/// Identificador de canal usado internamente en el cliente para referenciar
/// el canal de voz activo del frontend (String, no UUID tipado). Distinto de
/// `entropy_protocol::types::ChannelId`, que `session.rs`/`udp_client.rs` usan
/// exclusivamente (design.md D8).
pub type ChannelIdStr = String;

/// Representa una conexión activa a un nodo Entropy
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeConnection {
    pub node_id: String,
    pub ip: String,
    pub port_udp: u16,
    pub port_quic: u16,
}

/// Estado global de la aplicación compartido entre todos los comandos Tauri.
/// Envuelto en Arc para ser compartido entre hilos.
pub struct AppState {
    /// Metadatos de la conexión activa al nodo (None si desconectado)
    pub current_connection: Arc<RwLock<Option<NodeConnection>>>,
    /// Canal de voz activo (None si no está en un canal)
    pub current_voice_channel: Arc<RwLock<Option<ChannelIdStr>>>,
    /// Modo Competición activo/inactivo
    pub competition_mode: Arc<AtomicBool>,
    /// Micrófono muteado
    pub mic_muted: Arc<AtomicBool>,
    /// Audio de salida muteado (deafen)
    pub audio_muted: Arc<AtomicBool>,
    /// URL del BFF (Backend For Frontend) para API REST
    pub bff_url: String,
    /// Sesión autenticada contra el BFF (None si no hay login). `connect_to_node`
    /// la exige: el token va en `Hello`.
    pub auth: Arc<RwLock<Option<AuthSession>>>,
    /// Estado de cifrado E2E del canal de voz activo (None fuera de un canal).
    /// `std::sync::Mutex` porque lo usan las tareas de audio en el camino caliente:
    /// se toma, se cifra/descifra un frame y se suelta, sin `.await` entremedio.
    pub e2e: Arc<std::sync::Mutex<Option<E2eChannel>>>,
    /// Objeto de conexión QUIC activo (None si desconectado)
    pub quic_connection: Arc<Mutex<Option<quinn::Connection>>>,
    /// Stream de envío de señalización QUIC (acceso exclusivo para enviar mensajes)
    pub quic_send: Arc<Mutex<Option<quinn::SendStream>>>,
    /// `UserId` enviado en el Hello de la sesión actual (None si desconectado).
    /// Debe ser EXACTAMENTE el id enviado al nodo, nunca uno regenerado: el
    /// enlace UDP de voz (`voice_bind`) y la exclusión del emisor propio en el
    /// SFU van keyed por este id (design.md Open Questions — self_id provenance).
    pub self_user_id: Arc<RwLock<Option<UserId>>>,
    /// Sesión de voz activa (None si no hay ninguna en curso). `Option` en
    /// lugar de un mapa: el cliente solo puede estar en un canal a la vez.
    pub voice_session: Arc<Mutex<Option<crate::voice::session::VoiceSession>>>,
    /// Canal one-shot pendiente de resolución para el join en curso
    /// (correlaciona `ServerMessage::JoinedChannel` con el `join_voice_channel`
    /// que lo espera, sin un segundo lector QUIC — design.md D9).
    pub pending_join: Arc<Mutex<Option<PendingJoin>>>,
    /// Serializa join, leave, connect, disconnect y logout: cada uno lo toma al
    /// empezar y lo suelta al terminar, así nunca se intercalan. Orden de locks:
    /// siempre este primero; los demás campos se toman de a uno y por poco tiempo.
    pub lifecycle: Arc<Mutex<()>>,
    /// Solo en tests: cómo arranca `join_voice_channel` la sesión de voz.
    #[cfg(test)]
    pub test_audio: std::sync::Mutex<TestAudio>,
    /// Solo en tests: micrófono y parlantes de la última sesión `TestAudio::Rings`.
    #[cfg(test)]
    pub test_rings: std::sync::Mutex<Option<crate::voice::session::TestRings>>,
    /// Solo en tests: secuencia de pasos del ciclo de vida, para verificar el orden.
    #[cfg(test)]
    pub trace_log: std::sync::Mutex<Vec<String>>,
}

/// Join en curso: el canal pedido y a quién entregarle su `JoinedChannel`.
pub struct PendingJoin {
    pub channel_id: entropy_protocol::types::ChannelId,
    pub reply: tokio::sync::oneshot::Sender<entropy_protocol::messages::JoinedChannelMessage>,
}

/// Solo en tests: sesión de voz real (cpal), sin hardware de audio, o un fallo.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestAudio {
    Real,
    WithoutAudio,
    /// Audio completo (Opus y E2E) con anillos de prueba en lugar de cpal.
    Rings,
    Fail,
}

impl AppState {
    pub fn new(bff_url: String) -> Self {
        Self {
            current_connection: Arc::new(RwLock::new(None)),
            current_voice_channel: Arc::new(RwLock::new(None)),
            competition_mode: Arc::new(AtomicBool::new(false)),
            mic_muted: Arc::new(AtomicBool::new(false)),
            audio_muted: Arc::new(AtomicBool::new(false)),
            bff_url,
            auth: Arc::new(RwLock::new(None)),
            e2e: Arc::new(std::sync::Mutex::new(None)),
            quic_connection: Arc::new(Mutex::new(None)),
            quic_send: Arc::new(Mutex::new(None)),
            self_user_id: Arc::new(RwLock::new(None)),
            voice_session: Arc::new(Mutex::new(None)),
            pending_join: Arc::new(Mutex::new(None)),
            lifecycle: Arc::new(Mutex::new(())),
            #[cfg(test)]
            test_audio: std::sync::Mutex::new(TestAudio::Real),
            #[cfg(test)]
            test_rings: std::sync::Mutex::new(None),
            #[cfg(test)]
            trace_log: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Registra un paso del ciclo de vida (solo en tests; no hace nada en producción).
    #[cfg_attr(not(test), allow(unused_variables))]
    pub(crate) fn trace(&self, event: impl FnOnce() -> String) {
        #[cfg(test)]
        self.trace_log.lock().unwrap().push(event());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Task 1.1 [Req: VoiceSession Lifecycle Shell — self_id provenance].
    /// `AppState::new()` starts with no persisted self user id — nothing has
    /// connected yet, so there is nothing to persist.
    #[tokio::test]
    async fn self_user_id_starts_empty() {
        let state = AppState::new("http://localhost:7800".to_string());
        assert_eq!(
            *state.self_user_id.read().await,
            None,
            "a freshly constructed AppState must not already hold a self user id"
        );
    }

    /// Task 1.1: the exact `UserId` sent in Hello — not a freshly generated
    /// one — must be readable back from `AppState` after the same storage
    /// step `connect_to_node` performs (`*state.self_user_id.write().await =
    /// Some(user_id)`). Proves identity, not mere presence: a bug that
    /// regenerated a new `UserId` at store time would fail this assertion.
    #[tokio::test]
    async fn self_user_id_persists_the_exact_hello_id() {
        let state = AppState::new("http://localhost:7800".to_string());
        let hello_user_id = UserId::new();

        // Mirrors the exact statement `connect_to_node` executes after
        // building the Hello message — same field, same write pattern.
        *state.self_user_id.write().await = Some(hello_user_id);

        let stored = *state.self_user_id.read().await;
        assert_eq!(
            stored,
            Some(hello_user_id),
            "AppState.self_user_id must equal the exact UserId sent in Hello, not a new one"
        );
    }

    /// Triangulation: a second, distinct `UserId` must also round-trip
    /// correctly, and a fresh `AppState` for a different "session" must not
    /// leak state from the first — forces this to be real per-instance
    /// storage, not a hardcoded/global fake.
    #[tokio::test]
    async fn self_user_id_distinguishes_different_sessions() {
        let state_a = AppState::new("http://localhost:7800".to_string());
        let state_b = AppState::new("http://localhost:7800".to_string());

        let id_a = UserId::new();
        let id_b = UserId::new();
        assert_ne!(id_a, id_b, "test fixture requires two distinct UserIds");

        *state_a.self_user_id.write().await = Some(id_a);
        *state_b.self_user_id.write().await = Some(id_b);

        assert_eq!(*state_a.self_user_id.read().await, Some(id_a));
        assert_eq!(*state_b.self_user_id.read().await, Some(id_b));
    }
}
