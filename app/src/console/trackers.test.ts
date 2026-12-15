import { describe, expect, it } from "vitest";
import { ApiError } from "./api";
import { myTrackerLine, orgTrackerLine, placeRefusal, tokenRefusal, trackerPlace } from "./Trackers";

describe("issue trackers", () => {
  it("names where a tracker lives", () => {
    expect(trackerPlace({ kind: "jira", site: "acme.atlassian.net" })).toBe("acme.atlassian.net");
    expect(trackerPlace({ kind: "linear", workspace: "acme" })).toBe("linear.app/acme");
    expect(trackerPlace({ kind: "linear" })).toBeNull();
  });
  it("says what the org chose and how many people connected", () => {
    expect(orgTrackerLine({ kind: "jira", on: false })).toMatch(/^Off\. Turn it on with your Jira site/);
    expect(orgTrackerLine({ kind: "jira", on: true, site: "acme.atlassian.net", connected: 3, members: 5 })).toBe("acme.atlassian.net · 3 of 5 people connected");
    expect(orgTrackerLine({ kind: "linear", on: true, workspace: "acme" })).toBe("linear.app/acme");
  });
  it("says how a person is connected, once per place", () => {
    expect(myTrackerLine("linear", undefined)).toMatch(/^Connect your own Linear account/);
    expect(myTrackerLine("jira", { kind: "jira", email: "dana@acme.example", orgs: [{ org: "o1", site: "acme.atlassian.net" }, { org: "o2", site: "acme.atlassian.net" }] }))
      .toBe("Connected as dana@acme.example · acme.atlassian.net");
  });
  it("puts a refusal in words", () => {
    expect(placeRefusal("jira", " nope ", new ApiError("x", 422, "site_not_found"))).toBe("Quark couldn't find a Jira site at nope. Check the name and try again.");
    expect(placeRefusal("jira", "x.example", new ApiError("x", 400, null))).toMatch(/\.atlassian\.net/);
    expect(tokenRefusal("jira", new ApiError("x", 422, "refused"))).toMatch(/^Jira didn't accept this API token for that email/);
    expect(tokenRefusal("linear", new ApiError("x", 502, "check_failed"))).toBe("Linear couldn't be reached to check it. Try again in a minute.");
    expect(tokenRefusal("linear", new ApiError("x", 403, "tracker_off"))).toMatch(/hasn't turned Linear on/);
  });
});
