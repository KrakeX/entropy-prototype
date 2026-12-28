import { describe, it, expect, vi, beforeEach } from "vite-plus/test";

vi.mock("../utils/tauri.js", () => ({
  invoke: vi.fn(),
  isTauri: vi.fn(() => false),
}));

const listeners = {};
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name, cb) => {
    listeners[name] = cb;
    return () => {};
  }),
}));

import { invoke, isTauri } from "../utils/tauri.js";
import {
  voiceJoin,
  joinVoiceChannelByName,
  leaveVoiceChannel,
  toggleMute,
  toggleDeafen,
  listenForVoiceClosed,
} from "./voiceJoin.svelte.js";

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

describe("voiceJoin store — S4 voice controls", () => {
  beforeEach(() => {
    invoke.mockReset();
    voiceJoin.status = "joined";
    voiceJoin.channelName = "Lobby";
    voiceJoin.channelInfo = { id: "abc", name: "Lobby", participants: [] };
    voiceJoin.error = null;
    voiceJoin.controlError = null;
    voiceJoin.micMuted = false;
    voiceJoin.deafened = false;
  });

  it("toggleMute calls toggle_mute and shows the value the backend returned", async () => {
    invoke.mockResolvedValue(true);
    await toggleMute();
    expect(invoke).toHaveBeenCalledWith("toggle_mute", {}, true);
    expect(voiceJoin.micMuted).toBe(true);

    // The backend is the source of truth, not a local flip.
    invoke.mockResolvedValue(true);
    await toggleMute();
    expect(voiceJoin.micMuted).toBe(true);
  });

  it("toggleDeafen calls toggle_deafen and shows the value the backend returned", async () => {
    invoke.mockResolvedValue(true);
    await toggleDeafen();
    expect(invoke).toHaveBeenCalledWith("toggle_deafen", {}, true);
    expect(voiceJoin.deafened).toBe(true);
    invoke.mockResolvedValue(false);
    await toggleDeafen();
    expect(voiceJoin.deafened).toBe(false);
  });

  it("a toggle error is surfaced and the state is unchanged", async () => {
    invoke.mockRejectedValue("fallo del backend");
    await toggleMute();
    expect(voiceJoin.micMuted).toBe(false);
    expect(voiceJoin.controlError).toBe("fallo del backend");
  });

  it("leaveVoiceChannel calls leave_voice_channel and resets the voice state", async () => {
    invoke.mockResolvedValue(null);
    await leaveVoiceChannel();
    expect(invoke).toHaveBeenCalledWith("leave_voice_channel", {}, null);
    expect(voiceJoin.status).toBe("idle");
    expect(voiceJoin.channelName).toBeNull();
    expect(voiceJoin.channelInfo).toBeNull();
    expect(voiceJoin.controlError).toBeNull();
  });

  it("a leave error is surfaced and the voice state is still reset", async () => {
    invoke.mockRejectedValue("error deteniendo la sesión de voz: x");
    await leaveVoiceChannel();
    expect(voiceJoin.status).toBe("idle");
    expect(voiceJoin.channelName).toBeNull();
    expect(voiceJoin.controlError).toBe("error deteniendo la sesión de voz: x");
  });

  it("a second join cannot start while one is in progress", async () => {
    voiceJoin.status = "idle";
    let resolveFirst;
    invoke.mockReturnValueOnce(new Promise((r) => (resolveFirst = r)));
    const first = joinVoiceChannelByName("Lobby");
    await joinVoiceChannelByName("Otra");
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(voiceJoin.channelName).toBe("Lobby");
    resolveFirst({ id: "abc", name: "Lobby", participants: [] });
    await first;
    expect(voiceJoin.status).toBe("joined");
  });

  it("a voice://joined event does not mark as joined a state the user already left", async () => {
    isTauri.mockReturnValue(true);
    await listenForVoiceClosed();
    invoke.mockResolvedValue(null);
    await leaveVoiceChannel();
    expect(voiceJoin.status).toBe("idle");

    // A late event (for example, a reply the node sent before our leave).
    listeners["voice://joined"]?.({
      payload: { channel_id: "abc", channel_type: "Voice", existing_participants: [] },
    });

    expect(voiceJoin.status).toBe("idle");
    expect(voiceJoin.channelInfo).toBeNull();
    isTauri.mockReturnValue(false);
  });

  it("connection://closed resets the voice state", async () => {
    isTauri.mockReturnValue(true);
    await listenForVoiceClosed();
    expect(listeners["connection://closed"]).toBeTypeOf("function");
    listeners["connection://closed"]({ payload: null });
    expect(voiceJoin.status).toBe("idle");
    expect(voiceJoin.channelName).toBeNull();
    isTauri.mockReturnValue(false);
  });
});
