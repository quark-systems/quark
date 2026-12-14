import { describe, expect, it } from "vitest";
import { clusterHref, pageHref, readRoute } from "./route";
import { deviceWord } from "./You";

describe("console routes", () => {
  it("reads a page and the org", () => {
    expect(readRoute({ pathname: "/console/people", search: "?org=org_a" })).toEqual({ page: "people", org: "org_a", cluster: null });
    expect(readRoute({ pathname: "/console/", search: "" })).toEqual({ page: "clusters", org: null, cluster: null });
  });
  it("reads one Project's page, at its new address and its old one", () => {
    expect(readRoute({ pathname: "/console/projects/dp_0123", search: "?org=o" })).toEqual({ page: "clusters", org: "o", cluster: "dp_0123" });
    expect(readRoute({ pathname: "/console/projects", search: "" }).page).toBe("clusters");
    expect(readRoute({ pathname: "/console/clusters/dp_0123", search: "?org=o" }).cluster).toBe("dp_0123");
    expect(readRoute({ pathname: "/console/clusters/a%20b", search: "" }).cluster).toBeNull();
    expect(readRoute({ pathname: "/console/people/dp_1", search: "" }).cluster).toBeNull();
  });
  it("links back to the same places", () => {
    expect(pageHref("clusters", "o")).toBe("/console/?org=o");
    expect(clusterHref("dp_1", null)).toBe("/console/projects/dp_1");
  });
});

describe("the You page", () => {
  it("is a page of its own that keeps the org", () => {
    expect(readRoute({ pathname: "/console/you", search: "?org=o1" })).toEqual({ page: "you", org: "o1", cluster: null });
    expect(pageHref("you", "o1")).toBe("/console/you?org=o1");
  });
  it("names devices in words", () => {
    expect(deviceWord("web")).toBe("Browser");
    expect(deviceWord("browser")).toBe("Browser");
    expect(deviceWord("unknown device")).toBe("A device");
    expect(deviceWord("Matt's MacBook")).toBe("Matt's MacBook");
  });
});
