# Icon

The one icon set for Quark: 16px outline glyphs on a 16 grid, stroke 1.8, round caps, drawn in `currentColor`. Screens use `Icon` instead of hand-drawing SVG; a new glyph is added to the set (here and in the app's `ui/Icon.tsx`) when a screen needs one.

- Decorative by default (`aria-hidden`). Pass `label` only when the icon stands alone and carries meaning, such as the pin on a card.
- Icon-only controls use `IconButton`, which names the button instead.
- Color comes from the parent's text color: `ink-3` beside text, `ink` on hover, a state or kind token only when the icon carries that state.
- Sizes: 16 in controls and lists, 14 in tabs, 12 inside 11–12px meta lines. Never scale the stroke (`vector-effect: non-scaling-stroke` keeps it 1.8).
- Product marks and harness marks are not icons: they come from the Logos and Harnesses assets.

`QS.ICON_NAMES` lists every glyph.
