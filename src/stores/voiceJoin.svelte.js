import { invoke, isTauri } from '../utils/tauri.js';

/**
 * Estado del intento de unión a un canal de voz por nombre (design.md D8,
 * typed-name path / G2). El backend (`join_voice_channel`,
 * `voice::naming::channel_id_from_name`) es la única fuente de verdad para
 * la conversión String→ChannelId — este store nunca la deriva, solo
 * dispara el comando de Tauri y refleja su resultado.
 */
export const voiceJoin = $state({
  status: 'idle', // 'idle' | 'joining' | 'joined' | 'error'
  channelName: null,
  channelInfo: null,
  error: null,
});

let unlistenJoined = null;

/**
 * Dispara `join_voice_channel` con el nombre mostrado/tecleado del canal.
 * La conversión String→ChannelId (UUID literal o derivación por nombre)
 * ocurre íntegramente dentro del comando Tauri (design.md D8) — este store
 * nunca intenta resolverla ni normalizarla por su cuenta.
 * @param {string} name
 */
export async function joinVoiceChannelByName(name) {
  voiceJoin.status = 'joining';
  voiceJoin.channelName = name;
  voiceJoin.error = null;

  try {
    const info = await invoke('join_voice_channel', { channelId: name }, null);
    if (info === null) {
      // Fuera de Tauri (navegador/mock, ver utils/tauri.js#isTauri) — no
      // hay comando real que invocar; se mantiene idle en lugar de
      // simular un join que nunca ocurrió.
      voiceJoin.status = 'idle';
      return;
    }
    voiceJoin.channelInfo = info;
    voiceJoin.status = 'joined';
  } catch (err) {
    voiceJoin.status = 'error';
    voiceJoin.error = typeof err === 'string' ? err : String(err?.message ?? err);
  }
}

/**
 * Suscribe (una sola vez) el evento `voice://joined`, emitido por
 * `connection.rs` tras correlacionar la respuesta `JoinedChannel` del nodo
 * (design.md D9) — refleja un join confirmado incluso si no lo originó
 * esta invocación local.
 */
export async function listenForVoiceJoinedEvent() {
  if (!isTauri() || unlistenJoined) return;
  const { listen } = await import('@tauri-apps/api/event');
  unlistenJoined = await listen('voice://joined', (event) => {
    voiceJoin.channelInfo = event.payload;
    voiceJoin.status = 'joined';
  });
}
