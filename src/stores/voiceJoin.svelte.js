import { invoke, isTauri } from "../utils/tauri.js";

/**
 * Estado del intento de unión a un canal de voz por nombre (design.md D8,
 * typed-name path / G2). El backend (`join_voice_channel`,
 * `voice::naming::channel_id_from_name`) es la única fuente de verdad para
 * la conversión String→ChannelId — este store nunca la deriva, solo
 * dispara el comando de Tauri y refleja su resultado.
 */
export const voiceJoin = $state({
  status: "idle", // 'idle' | 'joining' | 'joined' | 'error'
  channelName: null,
  channelInfo: null,
  error: null,
  // Controles de voz: siempre el valor que devolvió el backend.
  micMuted: false,
  deafened: false,
  // Error de mute/deafen/salir, para mostrarlo junto a los controles.
  controlError: null,
});

let unlistenClosed = null;

let unlistenJoined = null;

/**
 * Dispara `join_voice_channel` con el nombre mostrado/tecleado del canal.
 * La conversión String→ChannelId (UUID literal o derivación por nombre)
 * ocurre íntegramente dentro del comando Tauri (design.md D8) — este store
 * nunca intenta resolverla ni normalizarla por su cuenta.
 * @param {string} name
 */
export async function joinVoiceChannelByName(name) {
  // Un solo join a la vez: el segundo no arranca mientras el primero sigue.
  if (voiceJoin.status === "joining") return;
  voiceJoin.status = "joining";
  voiceJoin.channelName = name;
  voiceJoin.error = null;

  try {
    const info = await invoke("join_voice_channel", { channelId: name }, null);
    if (info === null) {
      // Fuera de Tauri (navegador/mock, ver utils/tauri.js#isTauri) — no
      // hay comando real que invocar; se mantiene idle en lugar de
      // simular un join que nunca ocurrió.
      voiceJoin.status = "idle";
      return;
    }
    voiceJoin.channelInfo = info;
    voiceJoin.status = "joined";
  } catch (err) {
    voiceJoin.status = "error";
    voiceJoin.error = errorMessage(err);
  }
}

/**
 * Suscribe (una sola vez) el evento `voice://joined`, emitido por
 * `connection.rs` tras correlacionar la respuesta `JoinedChannel` del nodo
 * (design.md D9) — refleja un join confirmado incluso si no lo originó
 * esta invocación local. El payload es `VoiceJoinedEvent`
 * (`channel_id`, `channel_type`, `existing_participants`): el backend nunca
 * envía la clave de enlace UDP (`voice_bind_key`) a la interfaz web.
 */
export async function listenForVoiceJoinedEvent() {
  if (!isTauri()) return;
  const { listen } = await import("@tauri-apps/api/event");
  if (!unlistenJoined) {
    unlistenJoined = await listen("voice://joined", (event) => {
      voiceJoin.channelInfo = event.payload;
      voiceJoin.status = "joined";
    });
  }
  // Si el nodo cierra la conexión, el backend ya limpió la voz.
  if (!unlistenClosed) {
    unlistenClosed = await listen("connection://closed", () => resetVoiceState());
  }
}

function errorMessage(err) {
  return typeof err === "string" ? err : String(err?.message ?? err);
}

/** Vuelve al estado sin canal de voz (los toggles los conserva el backend). */
export function resetVoiceState() {
  voiceJoin.status = "idle";
  voiceJoin.channelName = null;
  voiceJoin.channelInfo = null;
  voiceJoin.error = null;
}

/**
 * Sale del canal de voz (`leave_voice_channel`). El backend limpia su estado
 * aunque falle, así que la UI también se resetea; el error se muestra.
 */
export async function leaveVoiceChannel() {
  voiceJoin.controlError = null;
  try {
    await invoke("leave_voice_channel", {}, null);
  } catch (err) {
    voiceJoin.controlError = errorMessage(err);
  } finally {
    resetVoiceState();
  }
}

/**
 * Alterna mute (`toggle_mute`) y muestra el valor que devolvió el backend.
 * Fuera de Tauri el fallback alterna localmente, para la demo web.
 */
export async function toggleMute() {
  voiceJoin.controlError = null;
  try {
    voiceJoin.micMuted = Boolean(await invoke("toggle_mute", {}, !voiceJoin.micMuted));
  } catch (err) {
    voiceJoin.controlError = errorMessage(err);
  }
}

/** Alterna deafen (`toggle_deafen`); igual que `toggleMute`. */
export async function toggleDeafen() {
  voiceJoin.controlError = null;
  try {
    voiceJoin.deafened = Boolean(await invoke("toggle_deafen", {}, !voiceJoin.deafened));
  } catch (err) {
    voiceJoin.controlError = errorMessage(err);
  }
}
