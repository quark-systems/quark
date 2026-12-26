#!/usr/bin/env python3
"""Draws the bundled "Quark Spinner" fallback font (app/src/term/spinner.ttf).

OpenCode's `mini` interface draws its work spinner (`tui.mini.work_spinner`)
with one-cell block glyphs. The style list and every frame below come from the
`sp` table in the opencode 2.6.7 binary installed here (the same table the
config schema lists for `work_spinner`):

- block-soft-slide:   U+1FBE6, U+1FBE7
- block-soft-sweep:   U+1FBE6, U+1FBE7, U+1CD14, U+1CD33, U+1CD2F
- block-low-comet:    U+1FBE6, U+1FBE7, U+1CD48, U+1CD14, U+1CD06, U+1CD23,
                      U+1CD96, U+2597, U+1CDCB, U+2582, U+1CDBB, U+2596
- block-low-duet:     U+1CDA0, U+1CD74, U+1CDB7, U+1CD3D, U+1CD69, U+1CD27
- block-shuttle:      U+1FBE6, U+1FBE7
- block-bridge:       U+1FBE6, U+1FBE7, U+1CD33
- block-squeeze:      U+1FBE6, U+1FBE7, U+1CD09, U+1CD18
- small-toggle:       U+25AB, U+25AA
- square-toggle:      U+25A1, U+25A0
- grow-shrink:        U+25AB, U+25AA, U+25A0
- quadrant-orbit:     U+2598, U+259D, U+2597, U+2596
- crosshatch:         U+25A7, U+25A9, U+25A8
- density-wave:       U+2591, U+2592, U+2593, U+2588
- seed:               U+25AA

OpenCode builds the block-* frames from an 8-bit mask (`ky` in the binary):
bit 0 is octant 1 (top-left), bit 1 octant 2, and so on, row by row; a mask
with no special case maps to the BLOCK OCTANT code point for exactly those
octants, and the special cases are the ordinary block/quadrant characters
(U+2582, U+2588, U+2591-U+259D, U+25A0, U+25A1, U+25A7-U+25AB) plus
U+1FBE6/U+1FBE7.

No font installed on a headless Linux host covers U+1CD00-U+1CDFF or
U+1FBE6/U+1FBE7 (checked against every font on this host, including DejaVu,
Liberation and Noto Mono), so those 19 characters show as the
missing-character box. The other characters above are in the ordinary block
elements / geometric shapes ranges, which DejaVu Sans Mono, Liberation Mono
and FreeMono all cover, so they are left to the user's fonts. This font
therefore contains only the 19 uncovered characters, each drawn as the
rectangles its Unicode name (Symbols for Legacy Computing / Block Elements)
gives: a cell split into 4 rows by 2 columns of octants, each half the cell
wide and a quarter of its height, so neighbours join without gaps. The
advance is 0.6 em, the usual monospace width, and xterm measures its cell
width from "W", so these glyphs never change the size of ordinary text.

The font is Quark's own work, under the repo's MIT licence (see LICENSE).
Regenerate with:  python3 app/scripts/make-spinner-font.py
"""

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

UPM = 1000
ADVANCE = 600  # 0.6 em, the monospace width
HALF = ADVANCE // 2  # one octant wide
QUARTER = UPM // 4  # one octant tall

# Code point -> the octants its Unicode name fills, numbered 1-8 row by row
# from the top-left (1, 2 / 3, 4 / 5, 6 / 7, 8).
GLYPHS = {
    0x1CD06: (3, 4),  # BLOCK OCTANT-34
    0x1CD09: (5,),  # BLOCK OCTANT-5
    0x1CD14: (3, 4, 5),  # BLOCK OCTANT-345
    0x1CD18: (6,),  # BLOCK OCTANT-6
    0x1CD23: (3, 4, 6),  # BLOCK OCTANT-346
    0x1CD27: (5, 6),  # BLOCK OCTANT-56
    0x1CD2F: (4, 5, 6),  # BLOCK OCTANT-456
    0x1CD33: (3, 4, 5, 6),  # BLOCK OCTANT-3456
    0x1CD3D: (4, 7),  # BLOCK OCTANT-47
    0x1CD48: (3, 5, 7),  # BLOCK OCTANT-357
    0x1CD69: (4, 5, 6, 7),  # BLOCK OCTANT-4567
    0x1CD74: (3, 8),  # BLOCK OCTANT-38
    0x1CD96: (4, 6, 8),  # BLOCK OCTANT-468
    0x1CDA0: (3, 5, 6, 8),  # BLOCK OCTANT-3568
    0x1CDB7: (3, 4, 7, 8),  # BLOCK OCTANT-3478
    0x1CDBB: (5, 7, 8),  # BLOCK OCTANT-578
    0x1CDCB: (6, 7, 8),  # BLOCK OCTANT-678
    0x1FBE6: (3, 5),  # MIDDLE LEFT ONE QUARTER BLOCK
    0x1FBE7: (4, 6),  # MIDDLE RIGHT ONE QUARTER BLOCK
}


def octant_pen(octants):
    pen = TTGlyphPen(None)
    for n in octants:
        row, col = divmod(n - 1, 2)
        x0 = col * HALF
        y1 = UPM // 2 - row * QUARTER
        pen.moveTo((x0, y1 - QUARTER))
        pen.lineTo((x0 + HALF, y1 - QUARTER))
        pen.lineTo((x0 + HALF, y1))
        pen.lineTo((x0, y1))
        pen.closePath()
    return pen.glyph()


def main():
    names = [f"u{cp:04X}" for cp in sorted(GLYPHS)]
    fb = FontBuilder(UPM, isTTF=True)
    fb.setupGlyphOrder([".notdef"] + names)
    fb.setupCharacterMap({cp: f"u{cp:04X}" for cp in GLYPHS})
    fb.setupGlyf({".notdef": TTGlyphPen(None).glyph(),
                  **{f"u{cp:04X}": octant_pen(octants) for cp, octants in sorted(GLYPHS.items())}})
    # A glyph that has only right-column octants starts at ADVANCE / 2, so
    # its side bearing is that: a renderer that shifts by the bearing (as
    # Chromium does when drawing the outline) then lands it on the right
    # half instead of the left. A glyph with any left-column octant has
    # bearing 0, or its left octants would shift right too.
    fb.setupHorizontalMetrics({".notdef": (ADVANCE, 0),
                               **{f"u{cp:04X}": (ADVANCE, HALF if all(n % 2 == 0 for n in octants) else 0)
                                  for cp, octants in GLYPHS.items()}})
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
