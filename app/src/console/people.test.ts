import { describe, expect, it } from "vitest";
import { expires, invitee } from "./People";

describe("invitations", () => {
  it("names who a link is for", () => {
    expect(invitee({ login: "ravi-shah" })).toBe("@ravi-shah");
    expect(invitee({ login: null, email: "jo@acme.example" })).toBe("jo@acme.example");
    expect(invitee({})).toBe("Anyone with the link");
  });
  it("says when a link stops working", () => {
    const now = new Date(2026, 11, 14, 10, 0).getTime();
    expect(expires(new Date(2026, 11, 15, 9, 0).toISOString(), now)).toBe("Tomorrow");
    expect(expires(new Date(2026, 11, 14, 16, 10).toISOString(), now)).toMatch(/^Today, /);
    expect(expires(new Date(2026, 11, 20, 9, 0).toISOString(), now)).toBe(new Date(2026, 11, 20).toLocaleDateString(undefined, { month: "short", day: "numeric" }));
    expect(expires(null, now)).toBe("Never");
  });
});
