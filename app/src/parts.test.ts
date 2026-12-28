import { afterEach, describe, expect, it, vi } from "vitest";
import { entryScript, isLoadFailure, loadPart, PartError, whyNotLoaded } from "./parts";

const PAGE = "http://127.0.0.1:7391/dp/a/";
const index = (name: string) => `<!doctype html><head>
  <script>window.early = 1</script>
  <script type="module" crossorigin src="./assets/${name}"></script></head>`;
const OLD = PAGE + "assets/index-old.js";
const answer = (r: Partial<Response> & { html?: string }) =>
  vi.stubGlobal("fetch", vi.fn(async () => ({ ok: true, status: 200, redirected: false, text: async () => r.html ?? "", ...r })));
const gone = (url: string) => new TypeError(`Failed to fetch dynamically imported module: ${url}`);

afterEach(() => { vi.unstubAllGlobals(); });

describe("why a part didn't load", () => {
  it("finds the page's own script, resolved against the page", () => {
    expect(entryScript(index("index-old.js"), PAGE)).toBe(OLD);
    expect(entryScript("<p>Sign in</p>", PAGE)).toBeNull();
  });

  it("is an update when the server now names another script", async () => {
    answer({ html: index("index-new.js") });
    expect(await whyNotLoaded(OLD, PAGE)).toBe("updated");
  });

  it("is not an update when the page is still the current one, so a reload is never offered in a loop", async () => {
    answer({ html: index("index-old.js") });
    expect(await whyNotLoaded(OLD, PAGE)).toBe("failed");
  });

  it("is a lost connection when nothing answers, or only what sits in front of Quark", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => { throw new TypeError("Failed to fetch"); }));
    expect(await whyNotLoaded(OLD, PAGE)).toBe("unreachable");
    answer({ ok: false, status: 502 });
    expect(await whyNotLoaded(OLD, PAGE)).toBe("unreachable");
  });

  it("claims no update from a sign-in page", async () => {
    answer({ html: index("console.js"), redirected: true });
    expect(await whyNotLoaded(OLD, PAGE)).toBe("failed");
    answer({ html: "<form>Sign in</form>" });
    expect(await whyNotLoaded(OLD, PAGE)).toBe("failed");
  });

  it("knows each browser's words for a script that didn't load", () => {
    expect(isLoadFailure(gone(OLD))).toBe(true);
    expect(isLoadFailure(new TypeError(`error loading dynamically imported module: ${OLD}`))).toBe(true);
    expect(isLoadFailure(new TypeError("Importing a module script failed."))).toBe(true);
    expect(isLoadFailure(new Error("Parse error on line 2"))).toBe(false);
  });
});

describe("loadPart", () => {
  it("asks for a failed part under a new address each time, since Chromium remembers the failure", async () => {
    const url = PAGE + "assets/xterm-1.js";
    const again = vi.fn(async (_: string) => ({ make: 7 }) as Record<string, unknown>);
    const load = async (): Promise<{ make: number }> => { throw gone(url); };
    expect(await loadPart(load, "make", again)).toBe(7);
    expect(await loadPart(load, "make", again)).toBe(7);
    const asked = again.mock.calls.map(([u]) => u);
    expect(asked[0]).toMatch(/xterm-1\.js\?again=\d+$/);
    expect(new Set(asked).size).toBe(2);
  });

  it("asks again when the browser's error leaves the address out, as WebKit does", async () => {
    const again = vi.fn();
    let asked = 0;
    const load = async (): Promise<{ make: number }> => {
      if (++asked === 1) throw new TypeError("Importing a module script failed.");
      return { make: 7 };
    };
    expect(await loadPart(load, "make", again)).toBe(7);
    expect(asked).toBe(2);
    expect(again).not.toHaveBeenCalled();
  });

  it("says why when it stays gone, also when the error leaves the address out", async () => {
    vi.stubGlobal("document", { querySelector: () => ({ src: OLD }) });
    vi.stubGlobal("location", { href: PAGE + "#/t/1" });
    answer({ html: index("index-old.js") });
    const err = await loadPart(async () => { throw new TypeError("Importing a module script failed."); }, "x" as never).catch((e) => e);
    expect(err).toBeInstanceOf(PartError);
    expect(err.why).toBe("failed");
  });

  it("says why when it stays gone", async () => {
    vi.stubGlobal("document", { querySelector: () => ({ src: OLD }) });
    vi.stubGlobal("location", { href: PAGE + "#/t/1" });
    answer({ html: index("index-old.js") });
    const err = await loadPart(async () => { throw gone(OLD); }, "x" as never, async () => { throw gone(OLD); }).catch((e) => e);
    expect(err).toBeInstanceOf(PartError);
    expect(err.why).toBe("failed");
  });

  it("passes on an error the part itself threw", async () => {
    const bug = new Error("boom");
    await expect(loadPart(async () => { throw bug; }, "x" as never)).rejects.toBe(bug);
  });
});
