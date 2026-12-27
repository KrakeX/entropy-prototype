import { describe, it, expect, vi, beforeEach } from "vite-plus/test";

vi.mock("../utils/tauri.js", () => ({
  invoke: vi.fn(),
  isTauri: vi.fn(() => false),
  connectionStatus: vi.fn(async () => ({ status: "disconnected", source: "tauri" })),
}));

import { invoke } from "../utils/tauri.js";
import { app, goBack } from "./app.svelte.js";
import { voiceJoin } from "./voiceJoin.svelte.js";

describe("app store — S4 going back disconnects", () => {
  beforeEach(() => {
    invoke.mockReset();
    app.currentView = "channel";
    app.currentServer = { id: "n1", name: "nodo" };
    app.error = null;
    voiceJoin.status = "joined";
    voiceJoin.channelName = "Lobby";
    voiceJoin.channelInfo = { id: "c", name: "Lobby", participants: [] };
  });

  it("goBack invokes disconnect, returns to welcome and resets voice state", async () => {
    invoke.mockResolvedValue(null);
    await goBack();
    expect(invoke).toHaveBeenCalledWith("disconnect", {}, null);
    expect(app.currentView).toBe("welcome");
    expect(app.currentServer).toBeNull();
    expect(voiceJoin.status).toBe("idle");
    expect(voiceJoin.channelName).toBeNull();
    expect(app.error).toBeNull();
  });

  it("a disconnect error is shown, and the user still goes back", async () => {
    invoke.mockRejectedValue("error deteniendo la sesión de voz: x");
    await goBack();
    expect(app.currentView).toBe("welcome");
    expect(app.error).toBe("error deteniendo la sesión de voz: x");
    expect(voiceJoin.status).toBe("idle");
  });
});
