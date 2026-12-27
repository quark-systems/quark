// OpenCode's `mini` work-spinner styles use U+1FBE6/U+1FBE7 and 17 BLOCK
// OCTANT characters (U+1CD06–U+1CDCB), which no font on a headless Linux
// host covers. The app bundles a fallback so they draw as block glyphs
// instead of the missing-character box, without changing the size of
// ordinary text. The remaining spinner characters are ordinary block
// elements and geometric shapes, covered by the user's fonts.
import { expect, test } from "@playwright/test";

const open = (page: import("@playwright/test").Page, hash: string) => page.goto("/?daemon=http://127.0.0.1:7392" + hash);

// Every bundled glyph and the octants (1-8, row by row from the top-left)
// its Unicode name fills.
const SPINNER_GLYPHS: [number, number[]][] = [
  [0x1cd06, [3, 4]], [0x1cd09, [5]], [0x1cd14, [3, 4, 5]], [0x1cd18, [6]],
  [0x1cd23, [3, 4, 6]], [0x1cd27, [5, 6]], [0x1cd2f, [4, 5, 6]],
  [0x1cd33, [3, 4, 5, 6]], [0x1cd3d, [4, 7]], [0x1cd48, [3, 5, 7]],
  [0x1cd69, [4, 5, 6, 7]], [0x1cd74, [3, 8]], [0x1cd96, [4, 6, 8]],
  [0x1cda0, [3, 5, 6, 8]], [0x1cdb7, [3, 4, 7, 8]], [0x1cdbb, [5, 7, 8]],
  [0x1cdcb, [6, 7, 8]], [0x1fbe6, [3, 5]], [0x1fbe7, [4, 6]],
];

test("OpenCode's spinner glyphs draw as quarter blocks, and ordinary text keeps its width", async ({ page }, testInfo) => {
  await open(page, "#/p/website");
  await expect(page.getByTestId("connection")).toContainText("connected");
  await page.keyboard.press("Control+Backquote");
  const drawer = page.getByTestId("shell-drawer");
  const term = drawer.locator('[data-testid^="shell-term-"]').first();
  await expect(term).toContainText("$");

  // Put both spinner glyphs in the terminal itself, as OpenCode would.
  await term.click();
  await page.keyboard.type("🯦🯧");
  await expect(term).toContainText("🯦🯧");
  await page.screenshot({ path: testInfo.outputPath("spinner-glyphs.png") });

  const drawn = await page.evaluate(async () => {
    const el = [...document.querySelectorAll<HTMLElement>(".xterm *")].find((e) => getComputedStyle(e).fontFamily.includes("Quark Spinner"))
      ?? document.querySelector<HTMLElement>(".xterm");
    if (!el) return { error: "no .xterm element" };
    const style = getComputedStyle(el);
    const family = style.fontFamily;
    const size = parseFloat(style.fontSize) || 13;
    const ink = (ch: string) => {
      const canvas = document.createElement("canvas");
      canvas.width = 64; canvas.height = 32;
      const ctx = canvas.getContext("2d")!;
      ctx.fillStyle = "#fff"; ctx.fillRect(0, 0, 64, 32);
      ctx.fillStyle = "#000"; ctx.font = `${size}px ${family}`;
      ctx.textBaseline = "middle"; ctx.fillText(ch, 4, 16);
      const mid = 4 + ctx.measureText(ch).width / 2; // the glyph's own centre
      const d = ctx.getImageData(0, 0, 64, 32).data;
      let left = 0, right = 0;
      for (let y = 0; y < 32; y++) for (let x = 0; x < 64; x++) {
        if (d[(y * 64 + x) * 4] < 128) { if (x < mid) left++; else right++; }
      }
      return { left, right };
    };
    const widthOf = (fam: string) => {
      const probe = document.createElement("span");
      probe.textContent = "W".repeat(32);
      probe.style.cssText = `position:absolute;visibility:hidden;font: ${size}px ${fam};white-space:pre`;
      document.body.appendChild(probe);
      const w = probe.offsetWidth;
      probe.remove();
      return w;
    };
    return {
      family,
      loaded: document.fonts.check(`${size}px "Quark Spinner"`),
      leftGlyph: ink("🯦"),
      rightGlyph: ink("🯧"),
      widthWith: widthOf(family),
      widthWithout: widthOf(family.replace(/,\s*"Quark Spinner"/, "")),
    };
  });
  expect(drawn).not.toHaveProperty("error");
  // The fallback font is in, and each glyph's ink is on its own side of the
  // cell: a missing-character box would be centred in both.
  expect(drawn.loaded, `spinner font not loaded; stack: ${drawn.family}`).toBe(true);
  // Anti-aliasing spills a few pixels over the middle; the ink must still
  // sit mostly on the glyph's own side.
  expect(drawn.leftGlyph.left).toBeGreaterThan(3 * drawn.leftGlyph.right);
  expect(drawn.rightGlyph.right).toBeGreaterThan(3 * drawn.rightGlyph.left);
  // The fallback has no other glyphs, so "W" measures the same with it in the stack.
  expect(Math.abs(drawn.widthWith - drawn.widthWithout)).toBeLessThanOrEqual(0.5);
});

test("every BLOCK OCTANT spinner glyph draws its octants, one cell wide", async ({ page }, testInfo) => {
  await open(page, "#/p/website");
  await expect(page.getByTestId("connection")).toContainText("connected");
  await page.keyboard.press("Control+Backquote");
  const drawer = page.getByTestId("shell-drawer");
  const term = drawer.locator('[data-testid^="shell-term-"]').first();
  await expect(term).toContainText("$");

  // Put every spinner glyph in the terminal itself, as OpenCode would.
  const all = SPINNER_GLYPHS.map(([cp]) => String.fromCodePoint(cp)).join("");
  await term.click();
  await page.keyboard.type(all);
  await expect(term).toContainText(all);
  await page.screenshot({ path: testInfo.outputPath("spinner-octants.png") });

  const drawn = await page.evaluate((glyphs) => {
    const size = 60, x0 = 10, cy = 80;
    const canvas = document.createElement("canvas");
    canvas.width = 160; canvas.height = 160;
    const ctx = canvas.getContext("2d")!;
    ctx.font = `${size}px "Quark Spinner"`;
    ctx.textBaseline = "middle";
    // The font's ascent/descent are 800/-200, so textBaseline "middle" puts
    // font coordinate 300 at cy; octant row centres sit at 375, 125, -125, -375.
    const sample = (ch: string, octant: number) => {
      ctx.fillStyle = "#fff"; ctx.fillRect(0, 0, 160, 160);
      ctx.fillStyle = "#000"; ctx.fillText(ch, x0, cy);
      const row = Math.floor((octant - 1) / 2), col = (octant - 1) % 2;
      const x = Math.round(x0 + (col * 30 + 15) * size / 100);
      const y = Math.round(cy + (300 - (375 - row * 250)) * size / 1000);
      return ctx.getImageData(x, y, 1, 1).data[0] < 128;
    };
    return {
      loaded: document.fonts.check(`${size}px "Quark Spinner"`),
      glyphs: glyphs.map(([cp, octants]) => {
        const ch = String.fromCodePoint(cp);
        const filled: number[] = [];
        for (let n = 1; n <= 8; n++) if (sample(ch, n)) filled.push(n);
        return { cp, filled, expected: octants, width: ctx.measureText(ch).width };
      }),
    };
  }, SPINNER_GLYPHS);
  expect(drawn.loaded).toBe(true);
  for (const g of drawn.glyphs) {
    // A missing-character box would fill no octant pattern, and a wide
    // (CJK-style) advance would break the spinner's one-cell layout.
    expect(g.filled, `U+${g.cp.toString(16).toUpperCase()} octants`).toEqual(g.expected);
    expect(Math.abs(g.width - 36), `U+${g.cp.toString(16).toUpperCase()} width`).toBeLessThanOrEqual(1);
  }
});
