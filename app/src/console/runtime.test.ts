import { describe, expect, it } from "vitest";
import { mine } from "./runtime";
import type { CloudCluster } from "./api";

const cluster = (o: Partial<CloudCluster>): CloudCluster => ({
  id: "dp_1", name: "runtime", region: "cluster", status: "active", address: null, version: null,
  nodes: null, last_seen: null, created_at: "2026-12-01T00:00:00Z", created_by: "u_me", ...o,
});

describe("mine", () => {
  it("picks the new active runtime over an older one being deleted", () => {
    const list = [
      cluster({ id: "dp_old", status: "deleting", created_at: "2026-12-01T00:00:00Z" }),
      cluster({ id: "dp_new", status: "active", created_at: "2026-12-13T00:00:00Z" }),
    ];
    expect(mine(list, "u_me")?.id).toBe("dp_new");
  });
  it("finds nothing when only a deleting runtime is theirs", () => {
    expect(mine([cluster({ status: "deleting" })], "u_me")).toBeUndefined();
  });
  it("keeps a pending runtime, which is still starting", () => {
    expect(mine([cluster({ status: "pending" })], "u_me")?.id).toBe("dp_1");
  });
});
