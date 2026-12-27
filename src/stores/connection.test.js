import { describe, it, expect, vi, beforeEach } from "vite-plus/test";

vi.mock("../utils/tauri.js", () => ({
  isTauri: vi.fn(() => false),
  connectionStatus: vi.fn(async () => ({ status: "connected", source: "mock" })),
}));

const listeners = {};
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name, cb) => {
    listeners[name] = cb;
    return () => {};
  }),
}));

import { connectionStatus, isTauri } from "../utils/tauri.js";
import {
  connection,
  _transition,
  reconnect,
  refresh,
  listenForConnectionClosed,
} from "./connection.svelte.js";

describe("connection store", () => {
  beforeEach(() => {
    connection.status = "connecting";
  });

  it("initial state is connecting", () => {
    expect(connection.status).toBe("connecting");
  });

  it("allows the legal transition connecting -> connected", () => {
    _transition("connected");
    expect(connection.status).toBe("connected");
  });

  it("reconnect() from disconnected moves to reconnecting then connected", () => {
    connection.status = "disconnected";
    reconnect();
    expect(connection.status).toBe("reconnecting");
    _transition("connected");
    expect(connection.status).toBe("connected");
  });

  it("reconnect() from offline moves to reconnecting then connected", () => {
    connection.status = "offline";
    reconnect();
    expect(connection.status).toBe("reconnecting");
    _transition("connected");
    expect(connection.status).toBe("connected");
  });

  it("rejects the illegal transition connected -> offline (must pass through reconnecting/disconnected)", () => {
    connection.status = "connected";
    _transition("offline");
    expect(connection.status).toBe("connected");
  });
});

describe("connection store — S4 real status", () => {
  beforeEach(() => {
    connection.status = "connecting";
  });

  it("refresh resolves to disconnected when the backend says so", async () => {
    connectionStatus.mockResolvedValueOnce({ status: "disconnected", source: "tauri" });
    await refresh();
    expect(connection.status).toBe("disconnected");
  });

  it("a failing status check shows disconnected instead of staying on connecting", async () => {
    connectionStatus.mockRejectedValueOnce(new Error("boom"));
    await refresh();
    expect(connection.status).toBe("disconnected");
  });

  it("refresh moves to connected after a connect", async () => {
    connection.status = "disconnected";
    connectionStatus.mockResolvedValueOnce({ status: "connected", source: "tauri" });
    await refresh();
    expect(connection.status).toBe("connected");
  });

  it("connection://closed marks the connection disconnected", async () => {
    isTauri.mockReturnValue(true);
    connection.status = "connected";
    await listenForConnectionClosed();
    listeners["connection://closed"]({ payload: null });
    expect(connection.status).toBe("disconnected");
    isTauri.mockReturnValue(false);
  });
});
