import { describe, expect, it } from "vitest";
import { githubLine } from "./Connections";
import { ADMIN_PAGES, pageFor, readRoute } from "./route";

describe("Connections", () => {
  it("is a page of its own, for admins", () => {
    expect(readRoute({ pathname: "/console/connections", search: "?org=o" }).page).toBe("connections");
    expect(ADMIN_PAGES).toContain("connections");
    expect(pageFor("connections", false)).toBe("home");
  });
  it("says what is known about the GitHub connection, and no more", () => {
    const base = { ready: true, linkable: [] };
    expect(githubLine({ ...base, installation: { id: 1, account: "acme-robotics" } })).toBe("Organization acme-robotics");
    expect(githubLine({ ...base, installation: { id: 1, account: "dana", account_kind: "User", repositories: 1 } })).toBe("Account dana · 1 repository");
    expect(githubLine({ ...base, installation: { id: 1, account: "acme-robotics", repositories: 12, installed_by: { id: "u", name: "Dana Okafor" } } }))
      .toBe("Organization acme-robotics · 12 repositories · installed by Dana Okafor");
    expect(githubLine({ ...base, installation: null })).toBe("");
  });
});
