import { describe, expect, it } from "vitest";
import { personName, viaLine } from "./SignIn";
import { pageFor, readRoute } from "./route";

describe("sign-in page", () => {
  it("names people by login, else by GitHub id", () => {
    expect(personName({ login: "octocat", github_id: "583231" })).toBe("@octocat");
    expect(personName({ login: null, github_id: "583231" })).toBe("GitHub user 583231");
  });
  it("says why someone is on the list", () => {
    expect(viaLine({ via: "invitation", added_by: null })).toBe("Invited to an org");
    expect(viaLine({ via: "admin", added_by: "Matt" })).toBe("Added by Matt");
  });
  it("is only for deployment admins", () => {
    expect(readRoute({ pathname: "/console/sign-in", search: "" }).page).toBe("instance-access");
    expect(pageFor("instance-access", true, false)).toBe("home");
    expect(pageFor("instance-access", false, true)).toBe("instance-access");
  });
});
