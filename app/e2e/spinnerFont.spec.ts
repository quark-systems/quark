// OpenCode's `mini` spinner uses U+1FBE6 and U+1FBE7, which no font on a
// headless Linux host covers. The app bundles a two-glyph fallback so they
// draw as quarter blocks instead of the missing-character box, without
// changing the size of ordinary text.
import { expect, test } from "@playwright/test";

const open = (page: import("@playwright/test").Page, hash: string) => page.goto("/?daemon=http://127.0.0.1:7392" + hash);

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
