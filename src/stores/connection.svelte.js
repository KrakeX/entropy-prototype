import { connectionStatus } from '../utils/tauri.js';

/**
 * Tabla de transiciones legales del estado de conexión.
 * Cada estado mapea a la lista de estados a los que puede transicionar.
 */
export const LEGAL_TRANSITIONS = {
  connecting: ['connected', 'disconnected', 'offline'],
  connected: ['reconnecting', 'disconnected'],
  reconnecting: ['connected', 'disconnected', 'offline'],
  disconnected: ['reconnecting', 'connecting'],
  offline: ['reconnecting', 'connecting'],
};

export const connection = $state({ status: 'connecting' });

/**
 * Aplica una transición de estado si es legal según `LEGAL_TRANSITIONS`.
 * Transiciones ilegales se ignoran silenciosamente (no-op).
 * @param {string} next
 */
export function _transition(next) {
  const allowed = LEGAL_TRANSITIONS[connection.status] ?? [];
  if (allowed.includes(next)) {
    connection.status = next;
  }
}

/**
 * Arranca el ciclo de conexión simulado: connecting -> connected,
 * consultando el seam único en `tauri.js`.
 */
export function start() {
  connection.status = 'connecting';
  setTimeout(async () => {
    const result = await connectionStatus();
    _transition(result?.status === 'connected' ? 'connected' : 'disconnected');
  }, 0);
}

/**
 * Reintenta la conexión desde disconnected/offline: pasa por reconnecting
 * y luego consulta el seam para resolver a connected.
 */
export function reconnect() {
  _transition('reconnecting');
  setTimeout(async () => {
    const result = await connectionStatus();
    _transition(result?.status === 'connected' ? 'connected' : 'disconnected');
  }, 0);
}
