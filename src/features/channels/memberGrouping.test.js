import { describe, it, expect } from "vite-plus/test";
import { groupMembers, windowSlice, WINDOW_THRESHOLD } from "./memberGrouping.js";

const roles = [
  { id: "r1", label: "Capitán", hoist: true, position: 0 },
  { id: "r2", label: "Staff", hoist: true, position: 1 },
  { id: "r3", label: "Miembro", hoist: false, position: 2 },
];

describe("groupMembers", () => {
  it("groups hoisted roles (by position) before the default bucket, online before offline within each group", () => {
    const members = [
      { id: "m1", name: "Zeta", roleId: "r2", status: "online" },
      { id: "m2", name: "Alpha", roleId: "r1", status: "offline" },
      { id: "m3", name: "Beta", roleId: "r1", status: "online" },
      { id: "m4", name: "Gamma", roleId: null, status: "online" },
      { id: "m5", name: "Delta", roleId: null, status: "offline" },
    ];

    const groups = groupMembers(members, roles);

    expect(groups.map((g) => g.label)).toEqual(["Capitán", "Staff", "Sin Rol"]);

    const capitan = groups[0];
    expect(capitan.online.map((m) => m.name)).toEqual(["Beta"]);
    expect(capitan.offline.map((m) => m.name)).toEqual(["Alpha"]);

    const staff = groups[1];
    expect(staff.online.map((m) => m.name)).toEqual(["Zeta"]);
    expect(staff.offline).toEqual([]);

    const defaultGroup = groups[2];
    expect(defaultGroup.online.map((m) => m.name)).toEqual(["Gamma"]);
    expect(defaultGroup.offline.map((m) => m.name)).toEqual(["Delta"]);
  });

  it("renders a single default group with no empty hoisted-role sections when no member has a hoisted role", () => {
    const members = [
      { id: "m1", name: "Gamma", roleId: null, status: "online" },
      { id: "m2", name: "Delta", roleId: null, status: "offline" },
    ];

    const groups = groupMembers(members, roles);

    expect(groups.map((g) => g.label)).toEqual(["Sin Rol"]);
  });

  it("reports online/offline counts per group", () => {
    const members = [
      { id: "m1", name: "A", roleId: null, status: "online" },
      { id: "m2", name: "B", roleId: null, status: "online" },
      { id: "m3", name: "C", roleId: null, status: "online" },
      { id: "m4", name: "D", roleId: null, status: "online" },
      { id: "m5", name: "E", roleId: null, status: "online" },
      { id: "m6", name: "F", roleId: null, status: "offline" },
      { id: "m7", name: "G", roleId: null, status: "offline" },
      { id: "m8", name: "H", roleId: null, status: "offline" },
    ];

    const groups = groupMembers(members, roles);

    expect(groups[0].online.length).toBe(5);
    expect(groups[0].offline.length).toBe(3);
  });
});

describe("windowSlice", () => {
  it("returns the full list when items are below WINDOW_THRESHOLD", () => {
    const items = Array.from({ length: 20 }, (_, i) => ({ id: i }));
    const result = windowSlice(items, 0, 400, 32);
    expect(result.items.length).toBe(20);
    expect(result.windowed).toBe(false);
  });

  it("returns a bounded slice when items exceed WINDOW_THRESHOLD given scrollTop/containerHeight", () => {
    const items = Array.from({ length: 500 }, (_, i) => ({ id: i }));
    const result = windowSlice(items, 320, 400, 32);
    expect(result.windowed).toBe(true);
    expect(result.items.length).toBeLessThan(500);
    expect(result.items.length).toBeGreaterThan(0);
  });

  it("exposes WINDOW_THRESHOLD as 100", () => {
    expect(WINDOW_THRESHOLD).toBe(100);
  });
});
