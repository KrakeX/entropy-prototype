import { describe, it, expect, vi, beforeEach } from "vite-plus/test";

const invokeMock = vi.fn();
let tauri = true;
vi.mock("../utils/tauri.js", () => ({
  invoke: (...args) => invokeMock(...args),
  isTauri: () => tauri,
}));

const resetVoiceState = vi.fn();
const refreshConnection = vi.fn();
vi.mock("./voiceJoin.svelte.js", () => ({ resetVoiceState: () => resetVoiceState() }));
vi.mock("./connection.svelte.js", () => ({ refresh: () => refreshConnection() }));

const { session, login, register, logout, loadSession } = await import("./session.svelte.js");

beforeEach(() => {
  invokeMock.mockReset();
  resetVoiceState.mockReset();
  refreshConnection.mockReset();
  tauri = true;
  session.user = null;
  session.error = "";
});

describe("session store", () => {
  it("login guarda el usuario devuelto por el backend", async () => {
    invokeMock.mockResolvedValueOnce({ user_id: "u1", username: "ana" });
    expect(await login("http://bff", "ana", "contraseña-larga")).toBe(true);
    expect(session.user).toEqual({ user_id: "u1", username: "ana" });
    expect(invokeMock).toHaveBeenCalledWith(
      "login",
      { bffUrl: "http://bff", username: "ana", password: "contraseña-larga" },
      null,
    );
  });

  it("un error del backend queda en session.error y no hay usuario", async () => {
    invokeMock.mockRejectedValueOnce("credenciales inválidas");
    expect(await login("http://bff", "ana", "mala")).toBe(false);
    expect(session.user).toBeNull();
    expect(session.error).toBe("credenciales inválidas");
  });

  it("un login exitoso reinicia el estado de voz y de conexión (el backend cerró la conexión anterior)", async () => {
    invokeMock.mockResolvedValueOnce({ user_id: "u3", username: "eva" });
    expect(await login("http://bff", "eva", "contraseña-larga")).toBe(true);
    expect(resetVoiceState).toHaveBeenCalledTimes(1);
    expect(refreshConnection).toHaveBeenCalledTimes(1);
  });

  it("un login fallido no toca el estado de voz ni de conexión", async () => {
    session.user = { user_id: "u1", username: "ana" };
    invokeMock.mockRejectedValueOnce("credenciales inválidas");
    expect(await login("http://bff", "eva", "mala")).toBe(false);
    expect(session.user).toEqual({ user_id: "u1", username: "ana" });
    expect(resetVoiceState).not.toHaveBeenCalled();
    expect(refreshConnection).not.toHaveBeenCalled();
  });

  it("register crea la cuenta y luego inicia sesión", async () => {
    invokeMock
      .mockResolvedValueOnce({ user_id: "u2", username: "bea" })
      .mockResolvedValueOnce({ user_id: "u2", username: "bea" });
    expect(await register("http://bff", "bea", "contraseña-larga")).toBe(true);
    expect(invokeMock.mock.calls.map((c) => c[0])).toEqual(["register", "login"]);
    expect(session.user.username).toBe("bea");
  });

  it("logout borra el usuario", async () => {
    session.user = { user_id: "u1", username: "ana" };
    invokeMock.mockResolvedValueOnce(null);
    await logout();
    expect(session.user).toBeNull();
  });

  it("en el navegador entra como demo sin llamar al backend", async () => {
    tauri = false;
    await loadSession();
    expect(session.user.username).toBe("demo");
    expect(invokeMock).not.toHaveBeenCalled();
  });
});
