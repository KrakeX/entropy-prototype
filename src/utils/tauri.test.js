import { describe, it, expect, vi, beforeEach, afterEach } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { connectionStatus } from "./tauri.js";

describe("connectionStatus — S4 real status command", () => {
  beforeEach(() => {
    tauriInvoke.mockReset();
    globalThis.window = { __TAURI_INTERNALS__: {} };
  });
  afterEach(() => {
    delete globalThis.window;
  });

  it("calls get_connection_status and maps connected: true to connected", async () => {
    tauriInvoke.mockResolvedValue({ connected: true, node_id: "n1" });
    const result = await connectionStatus();
    expect(tauriInvoke).toHaveBeenCalledWith("get_connection_status", {});
    expect(result.status).toBe("connected");
  });

  it("maps connected: false to disconnected", async () => {
    tauriInvoke.mockResolvedValue({ connected: false, node_id: null });
    expect((await connectionStatus()).status).toBe("disconnected");
  });

  it("a failing command shows as disconnected and keeps the error", async () => {
    tauriInvoke.mockRejectedValue("comando no encontrado");
    const result = await connectionStatus();
    expect(result.status).toBe("disconnected");
    expect(result.error).toBe("comando no encontrado");
  });

  it("outside Tauri the browser demo stays connected", async () => {
    delete globalThis.window;
    const result = await connectionStatus();
    expect(tauriInvoke).not.toHaveBeenCalled();
    expect(result).toEqual({ status: "connected", source: "mock" });
  });
});
