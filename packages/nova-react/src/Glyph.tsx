import { GLYPH_PATH, GLYPH_VIEWBOX } from "@freqlab/nova-theme";

/** The Freqlab glyph as an inline SVG labelled "Freqlab", styled by `.nova-glyph`. */
export function Glyph() {
  return (
    <svg className="nova-glyph" viewBox={GLYPH_VIEWBOX} role="img" aria-label="Freqlab">
      <path d={GLYPH_PATH} />
    </svg>
  );
}
