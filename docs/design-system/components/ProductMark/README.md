# ProductMark

The product's brand mark and name: the first thing at the top of the navigation, once per screen, and inside a control that opens the product. It draws the small-size cell mark (the Logos assets' `-small` drawings): Quark is the cell with two units, one leaving through the cut corner; Gluon is the cell holding a closed inner cell; Quark Systems is the cell with one unit.

By default the mark is bare, 20px, in the product's color (`quark`, `gluon`, or `ink` for Quark Systems), with the name in 14px semibold `ink` beside it. That is how the Quark app's left list, the Quark Cloud console's nav and the sign-in pages all open. `name` replaces the words where the surface has its own name ("Quark Cloud"). On a filled button the mark takes the button's text color.

Pass `tile` for the mark in `on-fill` on a 22px tile in the product's color: use it only where several products are listed side by side. The product color is identity only: never reuse `gluon` or `quark` for state, and never use the mark as an org's or a person's picture. For anything 24px or larger, use the Logos SVGs instead.
