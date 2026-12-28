import { invoke, isTauri } from "../utils/tauri.js";
import { resetVoiceState } from "./voiceJoin.svelte.js";
import { refresh as refreshConnection } from "./connection.svelte.js";

/**
 * Sesión del usuario contra el BFF.
 * - `user`: { user_id, username } o null si no hay login.
 * - En el navegador (demo sin Tauri) se entra como usuario de demostración,
 *   para que el prototipo web siga navegable.
 */
export const session = $state({ user: null, busy: false, error: "" });

export const DEFAULT_BFF_URL = "http://localhost:7800";

/** Carga la sesión vigente del backend (o la de demo en el navegador). */
export async function loadSession() {
  if (!isTauri()) {
    session.user = { user_id: "demo", username: "demo" };
    return;
  }
  session.user = await invoke("get_session", {}, null);
}

async function run(fn) {
  session.busy = true;
  session.error = "";
  try {
    return await fn();
  } catch (e) {
    session.error = e?.message ?? String(e);
    return null;
  } finally {
    session.busy = false;
  }
}

/**
 * Inicia sesión. Devuelve true si quedó autenticado. Un login exitoso cierra en
 * el backend la conexión y la voz de la sesión anterior, así que la UI también
 * las reinicia; uno fallido no toca nada.
 */
export async function login(bffUrl, username, password) {
  const user = await run(() => invoke("login", { bffUrl, username, password }, null));
  if (user) {
    session.user = user;
    resetVoiceState();
    void refreshConnection();
  }
  return Boolean(user);
}

/** Crea la cuenta y, si sale bien, inicia sesión con ella. */
export async function register(bffUrl, username, password) {
  const created = await run(() => invoke("register", { bffUrl, username, password }, null));
  if (!created) return false;
  return login(bffUrl, username, password);
}

export async function logout() {
  await run(() => invoke("logout", {}, null));
  session.user = null;
}
