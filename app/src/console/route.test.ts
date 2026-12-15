import { describe, expect, it } from "vitest";
import { pageFor, pageHref, readRoute, routeHref, runtimeHref } from "./route";
import { deviceWord } from "./Account";

describe("console routes", () => {
  it("reads a page and the org", () => {
    expect(readRoute({ pathname: "/console/people", search: "?org=org_a" })).toEqual({ page: "people", org: "org_a", runtime: null });
    expect(readRoute({ pathname: "/console/", search: "" })).toEqual({ page: "home", org: null, runtime: null });
    expect(readRoute({ pathname: "/console", search: "" }).page).toBe("home");
    expect(readRoute({ pathname: "/console/nonsense", search: "" }).page).toBe("home");
    expect(readRoute({ pathname: "/console/projects", search: "" }).page).toBe("projects");
  });
  it("opens the page that replaced an old address", () => {
    expect(readRoute({ pathname: "/console/tools", search: "?org=o" })).toEqual({ page: "agents", org: "o", runtime: null });
    expect(readRoute({ pathname: "/console/you", search: "?org=o1" })).toEqual({ page: "account", org: "o1", runtime: null });
    expect(readRoute({ pathname: "/console/clusters", search: "" }).page).toBe("projects");
  });
  it("puts a runtime's page under Usage, at its new address and its old ones", () => {
    expect(readRoute({ pathname: "/console/usage/dp_0123", search: "?org=o" })).toEqual({ page: "usage", org: "o", runtime: "dp_0123" });
    expect(readRoute({ pathname: "/console/projects/dp_0123", search: "?org=o" })).toEqual({ page: "usage", org: "o", runtime: "dp_0123" });
    expect(readRoute({ pathname: "/console/clusters/dp_0123", search: "" }).runtime).toBe("dp_0123");
    expect(readRoute({ pathname: "/console/clusters/a%20b", search: "" }).runtime).toBeNull();
    expect(readRoute({ pathname: "/console/people/dp_1", search: "" }).runtime).toBeNull();
  });
  it("links back to the same places", () => {
    expect(pageHref("home", "o")).toBe("/console/?org=o");
    expect(pageHref("account", null)).toBe("/console/account");
    expect(runtimeHref("dp_1", null)).toBe("/console/usage/dp_1");
    expect(routeHref(readRoute({ pathname: "/console/tools", search: "?org=o" }))).toBe("/console/agents?org=o");
    expect(routeHref(readRoute({ pathname: "/console/projects/dp_1", search: "" }))).toBe("/console/usage/dp_1");
  });
  it("sends a member who asks for an admin page to Home", () => {
    expect(pageFor("people", false)).toBe("home");
    expect(pageFor("usage", false)).toBe("home");
    expect(pageFor("projects", false)).toBe("projects");
    expect(pageFor("account", false)).toBe("account");
    expect(pageFor("settings", true)).toBe("settings");
  });
});

describe("the account page", () => {
  it("names devices in words", () => {
    expect(deviceWord("web")).toBe("Browser");
    expect(deviceWord("browser")).toBe("Browser");
    expect(deviceWord("unknown device")).toBe("A device");
    expect(deviceWord("Matt's MacBook")).toBe("Matt's MacBook");
  });
});
