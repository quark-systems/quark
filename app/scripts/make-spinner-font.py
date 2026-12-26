#!/usr/bin/env python3
"""Draws the bundled "Quark Spinner" fallback font (app/src/term/spinner.ttf).

OpenCode's `mini` interface draws its work spinner with two characters from
Symbols for Legacy Computing, captured from a throwaway pty while it was
working and while it was idle:

- U+1FBE6 MIDDLE LEFT ONE QUARTER BLOCK
- U+1FBE7 MIDDLE RIGHT ONE QUARTER BLOCK

No font installed on a headless Linux host covers them, so the terminal
showed the missing-character box. The glyphs are plain rectangles, so this
draws them here instead of bundling a third-party font: one rectangle in the
left half of the cell, one in the right half, each half the cell's height,
centred vertically, exactly as the names say. The advance is 0.6 em, the
usual monospace width, and xterm measures its cell width from "W", so these
glyphs never change the size of ordinary text.

The font is Quark's own work, under the repo's MIT licence (see LICENSE).
Regenerate with:  python3 app/scripts/make-spinner-font.py
"""

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

UPM = 1000
ADVANCE = 600  # 0.6 em, the monospace width


def rect_pen(x0, y0, x1, y1):
    pen = TTGlyphPen(None)
    pen.moveTo((x0, y0))
    pen.lineTo((x1, y0))
    pen.lineTo((x1, y1))
    pen.lineTo((x0, y1))
    pen.closePath()
    return pen.glyph()


def main():
    fb = FontBuilder(UPM, isTTF=True)
    fb.setupGlyphOrder([".notdef", "u1FBE6", "u1FBE7"])
    fb.setupCharacterMap({0x1FBE6: "u1FBE6", 0x1FBE7: "u1FBE7"})
    fb.setupGlyf({
        ".notdef": TTGlyphPen(None).glyph(),
        # Half the cell wide, half the cell tall, centred vertically.
        "u1FBE6": rect_pen(0, -250, ADVANCE // 2, 250),
        "u1FBE7": rect_pen(ADVANCE // 2, -250, ADVANCE, 250),
    })
    # The side bearing is the glyph's leftmost point: u1FBE7 starts at
    # ADVANCE / 2, and a renderer that shifts by the bearing would draw it
    # over the left half instead.
    fb.setupHorizontalMetrics({".notdef": (ADVANCE, 0), "u1FBE6": (ADVANCE, 0), "u1FBE7": (ADVANCE, ADVANCE // 2)})
    fb.setupHorizontalHeader(ascent=800, descent=-200, lineGap=0)
    fb.setupNameTable({
        "familyName": "Quark Spinner",
        "styleName": "Regular",
        "fullName": "Quark Spinner Regular",
        "version": "1.0",
        "copyright": "Copyright (c) 2026 quark-systems. MIT License.",
        "manufacturer": "quark-systems",
        "designer": "quark-systems",
    })
    fb.setupOS2(sTypoAscender=800, sTypoDescender=-200, sTypoLineGap=0,
                usWinAscent=800, usWinDescent=200, fsSelection=0x40)
    fb.setupPost()
    fb.save("app/src/term/spinner.ttf")


if __name__ == "__main__":
    main()
