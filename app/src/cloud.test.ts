import { describe, expect, it } from "vitest";
import { invitationLink, pageCluster } from "./cloud";
import { clusterState } from "./screens/Admin";

describe("pageCluster", () => {
  it("reads the Cluster from a /dp/<id>/ base path", () => {
    expect(pageCluster("/dp/dp_0123abc/")).toBe("dp_0123abc");
    expect(pageCluster("/dp/dp_0123abc/index.html")).toBe("dp_0123abc");
  });
  it("is null anywhere else", () => {
    expect(pageCluster("/")).toBeNull();
    expect(pageCluster("/dp/")).toBeNull();
    expect(pageCluster("/app/dp/x/")).toBeNull();
  });
});

describe("clusterState", () => {
  const now = Date.parse("2026-12-13T12:00:00Z");
  it("is Starting until the core registers", () => {
    expect(clusterState({ status: "pending", last_seen: null }, now).word).toBe("Starting");
    expect(clusterState({ status: "failed", last_seen: null }, now).word).toBe("Couldn't start");
  });
  it("is Running with a recent heartbeat", () => {
    expect(clusterState({ status: "active", last_seen: "2026-12-13T11:59:30Z" }, now).word).toBe("Running");
  });
  it("is Not running once heartbeats stop", () => {
    expect(clusterState({ status: "active", last_seen: "2026-12-13T11:50:00Z" }, now).word).toBe("Not running");
    expect(clusterState({ status: "active", last_seen: null }, now).word).toBe("Not running");
  });
});

describe("invitationLink", () => {
  it("is Quark Cloud's invite page for the code", () => {
    expect(invitationLink("https://quark.example.com/", "inv_abc")).toBe("https://quark.example.com/invite/inv_abc");
  });
});
