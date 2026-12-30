import { describe, expect, it, vi } from "vitest";
import { lostEscapeTakes } from "./useLostEscape";

// Fake elements: only what lostEscapeTakes asks for.
function fakeEl(opts: { state?: string | null; connected?: boolean; parent?: any; contains?: any[] } = {}) {
  const el: any = {
    isConnected: opts.connected ?? true,
    _parent: opts.parent ?? null,
    getAttribute: (name: string) => (name === "data-state" ? (opts.state ?? null) : null),
    closest: (sel: string) => (sel === '[role="dialog"]' && el._parent ? el._parent : null),
    contains: (other: any) => (opts.contains ?? []).includes(other),
    compareDocumentPosition: () => 0,
  };
  return el;
}
function key(target: any, extra: any = {}) {
  return { key: "Escape", defaultPrevented: false, isComposing: false, keyCode: 27, target, ...extra } as KeyboardEvent;
}

describe("lostEscapeTakes", () => {
  it("takes an unhandled Escape when this layer is on the page and alone", () => {
    vi.stubGlobal("document", { activeElement: null, querySelectorAll: () => [] });
    expect(lostEscapeTakes(key(fakeEl()), fakeEl())).toBe(true);
  });

  it("leaves a press whose target sits in another dialog without data-state (a plain dialog)", () => {
    const other = fakeEl();
    const target = fakeEl({ parent: other });
    vi.stubGlobal("document", { activeElement: null, querySelectorAll: () => [] });
    expect(lostEscapeTakes(key(target), fakeEl())).toBe(false);
  });

  it("takes a press whose target sits in a dialog that is just leaving (data-state=closed)", () => {
    const leaving = fakeEl({ state: "closed" });
    const target = fakeEl({ parent: leaving });
    vi.stubGlobal("document", { activeElement: null, querySelectorAll: () => [] });
    expect(lostEscapeTakes(key(target), fakeEl())).toBe(true);
  });

  it("takes a press inside its own layer, and one whose dialog contains the layer", () => {
    const own = fakeEl();
    vi.stubGlobal("document", { activeElement: null, querySelectorAll: () => [] });
    expect(lostEscapeTakes(key(fakeEl({ parent: own })), own)).toBe(true);
    const ancestor = fakeEl({ contains: [own] });
    expect(lostEscapeTakes(key(fakeEl({ parent: ancestor })), own)).toBe(true);
  });

  it("still leaves handled, composing and rename-field presses alone", () => {
    vi.stubGlobal("document", { activeElement: null, querySelectorAll: () => [] });
    expect(lostEscapeTakes(key(fakeEl(), { defaultPrevented: true }), fakeEl())).toBe(false);
    expect(lostEscapeTakes(key(fakeEl(), { isComposing: true }), fakeEl())).toBe(false);
    const rename = fakeEl();
    const target: any = { closest: (sel: string) => (sel === "[data-rename-field]" ? rename : null) };
    expect(lostEscapeTakes(key(target), fakeEl())).toBe(false);
  });
});
