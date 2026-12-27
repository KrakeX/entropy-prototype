import { connectionStatus, isTauri } from "../utils/tauri.js";

/**
 * Tabla de transiciones legales del estado de conexión.
 * Cada estado mapea a la lista de estados a los que puede transicionar.
 */
export const LEGAL_TRANSITIONS = {
  connecting: ["connected", "disconnected", "offline"],
  connected: ["reconnecting", "disconnected"],
  reconnecting: ["connected", "disconnected", "offline"],
  disconnected: ["reconnecting", "connecting"],
  offline: ["reconnecting", "connecting"],
};

export const connection = $state({ status: "connecting" });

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

/** Estado reportado por el backend; un fallo cuenta como desconectado. */
async function queryStatus() {
  try {
    const result = await connectionStatus();
    return result?.status === "connected" ? "connected" : "disconnected";
  } catch {
    return "disconnected";
  }
}

/**
 * Arranca el ciclo de conexión: connecting -> connected/disconnected,
 * consultando el seam único en `tauri.js`.
 */
export function start() {
  connection.status = "connecting";
  void listenForConnectionClosed();
  setTimeout(refresh, 0);
}

/**
 * Vuelve a consultar el backend (por ejemplo tras conectar o desconectar) y
 * refleja el resultado. Sale de cualquier estado hacia el que reporta.
 */
export async function refresh() {
  const next = await queryStatus();
  if (connection.status === next) return;
  if (!(LEGAL_TRANSITIONS[connection.status] ?? []).includes(next)) {
    _transition("reconnecting");
  }
  _transition(next);
}

/**
 * Reintenta la conexión desde disconnected/offline: pasa por reconnecting
 * y luego consulta el seam para resolver el estado real.
 */
export function reconnect() {
  _transition("reconnecting");
  setTimeout(async () => {
    _transition(await queryStatus());
  }, 0);
}

let unlistenClosed = null;

/**
 * Suscribe (una sola vez) `connection://closed`, que el backend emite cuando
 * el nodo cierra la conexión actual.
 */
export async function listenForConnectionClosed() {
  if (!isTauri() || unlistenClosed) return;
  const { listen } = await import("@tauri-apps/api/event");
  unlistenClosed = await listen("connection://closed", () => {
    _transition("disconnected");
  });
}
