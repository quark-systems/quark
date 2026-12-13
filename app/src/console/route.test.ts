import { describe, expect, it } from "vitest";
import { clusterHref, pageHref, readRoute } from "./route";

describe("console routes", () => {
  it("reads a page and the org", () => {
    expect(readRoute({ pathname: "/console/people", search: "?org=org_a" })).toEqual({ page: "people", org: "org_a", cluster: null });
    expect(readRoute({ pathname: "/console/", search: "" })).toEqual({ page: "clusters", org: null, cluster: null });
  });
  it("reads one Cluster's page", () => {
    expect(readRoute({ pathname: "/console/clusters/dp_0123", search: "?org=o" }).cluster).toBe("dp_0123");
    expect(readRoute({ pathname: "/console/clusters/a%20b", search: "" }).cluster).toBeNull();
    expect(readRoute({ pathname: "/console/people/dp_1", search: "" }).cluster).toBeNull();
  });
  it("links back to the same places", () => {
    expect(pageHref("clusters", "o")).toBe("/console/?org=o");
    expect(clusterHref("dp_1", null)).toBe("/console/clusters/dp_1");
  });
});
