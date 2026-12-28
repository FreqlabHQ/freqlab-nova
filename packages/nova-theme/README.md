# @freqlab/nova-theme

The Freqlab palette, type and glyph, as used by Nova's examples and templates.

```ts
import "@freqlab/nova-theme/theme.css";
import { GLYPH_PATH, GLYPH_VIEWBOX } from "@freqlab/nova-theme";
```

- `tokens.css` is the palette, type stacks and sizes alone (no fonts, no element styles),
  for pages that keep the system fonts; `theme.css` includes it.
- Light is the default; set `<html data-theme="dark">` for dark. Scenes, scopes and
  spectrums sit in `.nova-scope`, which is dark in both.
- The product name is set in Archivo (expanded, black, uppercase), the interface in
  Familjen Grotesk, and values, labels and data in Chivo Mono.
- Oxblood is only for markers, numbers and the glyph. The glyph is flat and one colour,
  oxblood (`glyph-oxblood.svg`, or `glyph-oxblood-dark.svg` on dark) or charcoal
  (`glyph-charcoal.svg`), with no box or decoration.

Plugins built for other brands replace this package with their own tokens; the class
names are the only contract the examples rely on.

Fonts: see `fonts/README.md` (SIL Open Font License 1.1).
