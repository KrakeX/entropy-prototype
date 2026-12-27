import { describe, it, expect, vi, beforeEach } from "vite-plus/test";

vi.mock("../utils/tauri.js", () => ({
  invoke: vi.fn(),
  isTauri: vi.fn(() => false),
}));

import { invoke } from "../utils/tauri.js";
import { voiceJoin, joinVoiceChannelByName } from "./voiceJoin.svelte.js";

/**
 * Task 4.7 [Req: UI Join Trigger — both scenarios]. This is the closest
 * automatable equivalent the project's test setup supports: no jsdom or
 * @testing-library/svelte is configured (package.json has neither), so a
 * true DOM-rendering Svelte component test is not available without adding
 * new dependencies. The actual UI trigger logic (invoke wiring, status
 * transitions, error surfacing) lives in this plain `.svelte.js` store —
 * same architectural pattern as `connection.svelte.js`/`connection.test.js`
 * already established in this codebase — so it is fully real, automated
 * RED→GREEN coverage of the join trigger, just not a rendered-DOM click.
 * The actual click-through in `VoiceChannel.svelte` remains a manual
 * verification note (see apply-progress).
 */
describe("voiceJoin store — typed-name join trigger (design.md D8/D9)", () => {
  beforeEach(() => {
    invoke.mockReset();
    voiceJoin.status = "idle";
    voiceJoin.channelName = null;
    voiceJoin.channelInfo = null;
    voiceJoin.error = null;
  });

  it("sets status to joining immediately, then joined on a successful backend reply", async () => {
    invoke.mockResolvedValue({ id: "abc", name: "Lobby", participants: [] });

    const pending = joinVoiceChannelByName("Lobby");
    expect(voiceJoin.status).toBe("joining");
    expect(voiceJoin.channelName).toBe("Lobby");

    await pending;

    expect(voiceJoin.status).toBe("joined");
    expect(voiceJoin.channelInfo).toEqual({ id: "abc", name: "Lobby", participants: [] });
    expect(invoke).toHaveBeenCalledWith("join_voice_channel", { channelId: "Lobby" }, null);
  });

  it("sets status to error with the backend message on rejection, never throws", async () => {
    invoke.mockRejectedValue("no hay conexión QUIC activa — conéctate a un nodo primero");

    await joinVoiceChannelByName("Lobby");

    expect(voiceJoin.status).toBe("error");
    expect(voiceJoin.error).toBe("no hay conexión QUIC activa — conéctate a un nodo primero");
  });

  it("leaves status idle when running outside Tauri (invoke resolves the mock fallback null)", async () => {
    invoke.mockResolvedValue(null);

    await joinVoiceChannelByName("Lobby");

    expect(voiceJoin.status).toBe("idle");
    expect(voiceJoin.channelInfo).toBeNull();
  });

  it("never derives the ChannelId itself — passes the raw typed name through untouched", async () => {
    invoke.mockResolvedValue({ id: "xyz", name: "Competitivo", participants: [] });

    await joinVoiceChannelByName("  Competitivo ");

    expect(invoke).toHaveBeenCalledWith(
      "join_voice_channel",
      { channelId: "  Competitivo " },
      null,
    );
  });
});
