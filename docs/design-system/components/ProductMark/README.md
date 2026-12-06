# ProductMark

The product's brand mark and name, top-left of the navigation and anywhere a product is named beside its mark. It draws the small-size cell mark (the Logos assets' `-small` drawings): Quark is the cell with two units, one leaving through the cut corner; Gluon is the cell holding a closed inner cell; Quark Systems is the cell with one unit.

By default the mark sits in `on-fill` on a 22px tile in the product's color (`quark`, `gluon`, or `ink` for Quark Systems). Pass `tile={false}` for the bare mark drawn in the product color. The product color is identity only: never reuse `gluon` or `quark` for state. For anything larger than 24px, use the Logos SVGs instead.
