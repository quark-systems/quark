import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, test } from "vitest";
import { SPINNER_FONT, TERM_FONT, withSpinnerFont } from "./types";

/** Code points mapped in a TTF's cmap, from its format 4 or format 12 subtables. */
function spinnerCodePoints(): number[] {
  const b = readFileSync(fileURLToPath(new URL("./spinner.ttf", import.meta.url)));
  const u16 = (o: number) => b.readUInt16BE(o);
  const u32 = (o: number) => b.readUInt32BE(o);
  let cmap = 0;
  for (let i = 0; i < u16(4); i++) {
    if (b.toString("ascii", 12 + i * 16, 16 + i * 16) === "cmap") cmap = u32(20 + i * 16);
  }
  const out = new Set<number>();
  for (let i = 0; i < u16(cmap + 2); i++) {
    const rec = cmap + 4 + i * 8;
    if (u16(rec) !== 3 || (u16(rec + 2) !== 1 && u16(rec + 2) !== 10)) continue;
    const sub = cmap + u32(rec + 4);
    if (u16(sub) === 4) {
      const segCount = u16(sub + 6) / 2;
      const ends = sub + 14, starts = ends + segCount * 2 + 2, deltas = starts + segCount * 2, offsets = deltas + segCount * 2;
      for (let s = 0; s < segCount; s++) {
        for (let cp = u16(starts + s * 2); cp <= u16(ends + s * 2); cp++) {
          const off = u16(offsets + s * 2);
          const gid = off === 0 ? (cp + u16(deltas + s * 2)) & 0xffff
            : u16(offsets + s * 2 + off + (cp - u16(starts + s * 2)) * 2);
          if (gid !== 0) out.add(cp);
        }
      }
    } else if (u16(sub) === 12) {
      for (let i = 0; i < u32(sub + 12); i++) {
        const start = u32(sub + 16 + i * 12), end = u32(sub + 20 + i * 12);
        for (let cp = start; cp <= end; cp++) out.add(cp);
      }
    }
  }
  return [...out].sort((a, b) => a - b);
}

describe("withSpinnerFont", () => {
  test("puts the spinner font after the named fonts and before generic monospace", () => {
    expect(withSpinnerFont(TERM_FONT)).toBe(
      '"JetBrains Mono", "DejaVu Sans Mono", "Liberation Mono", "Noto Color Emoji", "Quark Spinner", monospace',
    );
    expect(withSpinnerFont('"JetBrains Mono", monospace')).toBe('"JetBrains Mono", "Quark Spinner", monospace');
  });

  test("appends it when there is no generic family", () => {
    expect(withSpinnerFont('"JetBrains Mono"')).toBe('"JetBrains Mono", "Quark Spinner"');
  });

  test("does not add it twice", () => {
    const once = withSpinnerFont(TERM_FONT);
    expect(withSpinnerFont(once)).toBe(once);
    expect(once.split(SPINNER_FONT)).toHaveLength(2);
  });
});

describe("spinner.ttf", () => {
  // Every character OpenCode's `work_spinner` styles use that no common
  // monospace font covers: the BLOCK OCTANT frames and U+1FBE6/U+1FBE7.
  // The other spinner characters are ordinary block elements and geometric
  // shapes, left to the user's fonts. The font must cover exactly these.
  test("covers exactly the uncovered spinner characters", () => {
    expect(spinnerCodePoints()).toEqual([
      0x1cd06, 0x1cd09, 0x1cd14, 0x1cd18, 0x1cd23, 0x1cd27, 0x1cd2f, 0x1cd33,
      0x1cd3d, 0x1cd48, 0x1cd69, 0x1cd74, 0x1cd96, 0x1cda0, 0x1cdb7, 0x1cdbb,
      0x1cdcb, 0x1fbe6, 0x1fbe7,
    ]);
  });
});
