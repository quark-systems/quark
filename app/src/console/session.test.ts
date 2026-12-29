import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "./api";

describe("console session", () => {
  afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); });

  it("reloads the page and never settles when a new token belongs to a different sign-in", async () => {
    const sessions = ["s-alice", "s-bob"];
    const reload = vi.fn();
    vi.stubGlobal("location", { reload });
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/v1/auth/web/session")) {
        const session = sessions.shift() ?? "s-alice";
        return new Response(JSON.stringify({ access_token: `tok-${session}`, expires_in: 30, session }), { status: 200 });
      }
      const auth = new Headers(init?.headers).get("authorization") ?? "";
      const name = auth.includes("s-bob") ? "Bob" : "Alice";
      return new Response(JSON.stringify({ user: { id: name.toLowerCase(), name, login: name.toLowerCase() }, orgs: [] }), { status: 200 });
    }));
    await expect(api.me()).resolves.toMatchObject({ user: { name: "Alice" } });
    // The short token has lapsed, so the next call trades the cookie again: a
    // different sign-in, and the page reloads instead of showing its data.
    const second = api.me();
    await expect(Promise.race([second.then(() => "settled", () => "settled"), new Promise((r) => setTimeout(() => r("pending"), 25))])).resolves.toBe("pending");
    expect(reload).toHaveBeenCalledTimes(1);
  });
});
