import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

// Stand-ins for xterm.js and its addons: the test is about which terminals get their glyph atlas
// rebuilt, not about drawing.
const made: { clearTextureAtlas: ReturnType<typeof vi.fn> }[] = [];
let loseContext: (() => void) | undefined;
vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    options: Record<string, unknown> = {};
    clearTextureAtlas = vi.fn();
    constructor() { made.push(this); }
    loadAddon() {}
    onData() {}
    onBinary() {}
    onResize() {}
    open() {}
    dispose() {}
  },
}));
vi.mock("@xterm/addon-fit", () => ({ FitAddon: class { fit() {} } }));
vi.mock("@xterm/addon-webgl", () => ({
  WebglAddon: class {
    onContextLoss(f: () => void) { loseContext = f; }
    dispose() {}
  },
}));
vi.mock("@xterm/xterm/css/xterm.css", () => ({}));
vi.mock("../theme", () => ({ cssColor: () => "", isLight: () => false, SCHEME_EVENT: "quark:scheme" }));

let rebuild: () => void;
let createXterm: typeof import("./xterm").createXterm;
const opts = { cols: 80, rows: 24, fontFamily: "monospace", fontSize: 13, lineHeight: 1.15, renderer: "webgl" };
const cb = { onData() {}, onResize() {} };

beforeAll(async () => {
  // The module listens on the document; node has none, so give it a bare event target.
  vi.stubGlobal("document", new EventTarget());
  const m = await import("./xterm");
  createXterm = m.createXterm;
  rebuild = m.rebuildGlyphAtlases;
});

afterEach(() => vi.useRealTimers());

describe("glyph atlas after a lost WebGL context", () => {
  it("rebuilds every live terminal's atlas once a context is restored", async () => {
    vi.useFakeTimers();
    const before = made.length;
    const a = createXterm(opts, cb), b = createXterm(opts, cb);
    await a.open({} as HTMLElement);
    await b.open({} as HTMLElement);
    const [ta, tb] = made.slice(before);
    document.dispatchEvent(new Event("webglcontextrestored"));
    // Not before the addon's own restore handler has acquired its atlas again.
    expect(ta.clearTextureAtlas).not.toHaveBeenCalled();
    vi.runAllTimers();
    expect(ta.clearTextureAtlas).toHaveBeenCalledTimes(1);
    expect(tb.clearTextureAtlas).toHaveBeenCalledTimes(1);
  });

  it("rebuilds the others' atlas when a context is lost for good", async () => {
    const before = made.length;
    const a = createXterm(opts, cb);
    await a.open({} as HTMLElement);
    const lost = loseContext!;
    const b = createXterm(opts, cb);
    await b.open({} as HTMLElement);
    const tb = made[before + 1];
    lost();
    expect(a.kind).toBe("xterm-dom");
    expect(tb.clearTextureAtlas).toHaveBeenCalled();
  });

  it("skips disposed terminals", () => {
    const before = made.length;
    const a = createXterm(opts, cb);
    const t = made[before];
    (a.raw() as { dispose(): void }).dispose();
    rebuild();
    expect(t.clearTextureAtlas).not.toHaveBeenCalled();
  });
});
