import { describe, it, expect, beforeEach } from "vite-plus/test";
import { connection, _transition, reconnect } from "./connection.svelte.js";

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
