/**
 * Detecta si la app corre dentro de Tauri (desktop) o en el navegador (web/GitHub Pages).
 * Cuando corre en el navegador, `invoke` no está disponible y debemos usar mock data.
 */
export const isTauri = () => typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/**
 * Wrapper seguro sobre invoke que hace fallback al valor por defecto cuando no está en Tauri.
 * @template T
 * @param {string} command — nombre del comando Tauri
 * @param {object} [args] — argumentos del comando
 * @param {T} [fallback] — valor de retorno cuando no estamos en Tauri
 * @returns {Promise<T>}
 */
export async function invoke(command, args = {}, fallback = null) {
  if (!isTauri()) return fallback;
  const { invoke: tauriInvoke } = await import("@tauri-apps/api/core");
  return tauriInvoke(command, args);
}

/**
 * Seam único para el estado de conexión: consulta `get_connection_status`
 * (`connected: bool`) y lo traduce al estado de la UI. Un fallo del comando
 * se muestra como desconectado, con el error. Fuera de Tauri (demo web) el
 * estado simulado es conectado, para que el prototipo siga navegable.
 * @returns {Promise<{status: string, source: string, error?: string}>}
 */
export async function connectionStatus() {
  if (!isTauri()) return { status: "connected", source: "mock" };
  try {
    const result = await invoke("get_connection_status", {});
    return { status: result?.connected ? "connected" : "disconnected", source: "tauri" };
  } catch (e) {
    return { status: "disconnected", source: "tauri", error: e?.message ?? String(e) };
  }
}
