// Parameter maths shared with Rust (crates/nova_params). Both sides are tested against
// tests/fixtures/param-format.json so formatting and tapers can't drift apart.

/** Rounds half away from zero, like Rust's `f64::round` (`Math.round(-2.5)` is -2; Rust
 * gives -3), so stepped values match the plugin's exactly. */
export function roundHalfAway(value: number): number {
  return Math.sign(value) * Math.round(Math.abs(value));
}

/** plugin.toml `kind`: what values a parameter takes. Every kind but `float` is stepped. */
export type ParamKind = "float" | "int" | "bool" | "choice";
/** How a float parameter's values spread over its control's travel: evenly, logarithmically
 * (`min > 0`), by a power of `skew`, by `skew` outward from the middle, or through `curve`'s
 * points. */
export type ParamTaper = "linear" | "log" | "power" | "symmetric" | "curve";

/** One parameter as generated from plugin.toml. Values are plain (what DSP uses). */
export type ParamSpec = {
  /** plugin.toml `key`: permanent, and what every hook and component takes. */
  readonly key: string;
  /** The host ID: plugin.toml `host_id`, else {@link paramId} of `key`. */
  readonly id: number;
  /** The name hosts show: plugin.toml `name`, else the key in title case. */
  readonly name: string;
  /** What values it takes (`"float"` when plugin.toml leaves it out). */
  readonly kind: ParamKind;
  /** The lowest plain value; 0 for bool and choice. */
  readonly min: number;
  /** The highest plain value; 1 for bool, the last index for choice. */
  readonly max: number;
  /** The default plain value: plugin.toml `default`, else the first `snap` value, else `min`. */
  readonly default: number;
  /** Shown after the value (`"Hz"`, `"dB"`); empty for none. `"pan"` and `"note"` also
   * change how the value is written and read. */
  readonly unit: string;
  /** How values spread over the control's travel (float only; `"linear"` otherwise). */
  readonly taper: ParamTaper;
  /** Exponent for the `power` and `symmetric` tapers. */
  readonly skew: number;
  /** Float values snap to `min + k × step` (absent or 0: continuous). */
  readonly step?: number;
  /** Float values snap to the nearest of these legal values (ascending). */
  readonly snap?: readonly number[];
  /** `[position, value]` points of the `curve` taper, both ascending, `[0, min]` to `[1, max]`. */
  readonly curve?: readonly (readonly [number, number])[];
  /** Controls show the range reversed (maximum at the left or bottom); see `controlPosition`. */
  readonly inverted?: boolean;
  /** Left out of generic editors (`ParamPanel` without `keys`); plugin.toml
   * `hide_in_generic_ui`. */
  readonly hideInGenericUi?: boolean;
  /** The plugin formats this parameter's text itself (`Dsp::format_param`): in a host,
   * the text comes from the plugin; in the browser preview it's Nova's. */
  readonly customText?: boolean;
  /** Display precision for `float` parameters without a unit rule. */
  readonly precision: number;
  /** A choice parameter's names in index order; empty for other kinds. */
  readonly choices: readonly string[];
  /** The plugin.toml `[[group]]` key; empty for none. */
  readonly group: string;
  /** Hosts may automate it: plugin.toml `automatable`, always false for a read-only output. */
  readonly automatable: boolean;
  /** True only for the automatic bypass parameter, which hosts see as the plugin's bypass. */
  readonly bypass: boolean;
  /** An output the DSP writes (a meter): read it, don't set it. */
  readonly readonly?: boolean;
  /** Text for exact values (`[[-60, "-inf"]]`), shown instead of the number and parsed back. */
  readonly labels?: readonly (readonly [number, string])[];
};

const NOTE_LETTERS = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

/** MIDI note number as a name, middle C (60) as C4: with "#" as nova_params writes it (and
 * `parseText` reads it back), or with another `sharp` sign for display. */
export function noteName(value: number, sharp = "#"): string {
  const note = roundHalfAway(value);
  const letter = NOTE_LETTERS[((note % 12) + 12) % 12] ?? "";
  return `${letter.replace("#", sharp)}${Math.floor(note / 12) - 1}`;
}

function parseNote(lower: string): number | undefined {
  const match = lower.match(/^([a-g])(#|b(?=-?\d))?\s*(-?\d+)$/);
  if (!match) return undefined;
  const base = { c: 0, d: 2, e: 4, f: 5, g: 7, a: 9, b: 11 }[match[1] as "c"];
  const accidental = match[2] === "#" ? 1 : match[2] === "b" ? -1 : 0;
  return (Number(match[3]) + 1) * 12 + base + accidental;
}

function formatPan(spec: ParamSpec, value: number): string {
  const extent = Math.max(Math.abs(spec.min), Math.abs(spec.max)) || Number.MIN_VALUE;
  const percent = roundHalfAway((value / extent) * 100);
  if (percent === 0) return "C";
  return percent < 0 ? `${-percent}L` : `${percent}R`;
}

function parsePan(spec: ParamSpec, lower: string): number | undefined {
  const extent = Math.max(Math.abs(spec.min), Math.abs(spec.max));
  const compact = lower.replace(/\s+/g, "");
  if (["c", "center", "centre"].includes(compact)) return 0;
  const match = compact.match(/^(?:([lr])(\d+(?:\.\d+)?)%?|(\d+(?:\.\d+)?)%?([lr]))$/);
  if (!match) return undefined;
  const side = match[1] ?? match[4];
  const percent = Number(match[2] ?? match[3]);
  return ((side === "l" ? -1 : 1) * percent * extent) / 100;
}

/** Whether the parameter takes whole values only: every kind but `float`. */
export function isStepped(spec: ParamSpec): boolean {
  return spec.kind !== "float";
}

/** A plain value made legal for the parameter: clamped to its range, rounded for stepped
 * kinds, snapped to `step` or `snap` for floats; the default for a non-finite value.
 * Mirrors nova_params. */
export function clampPlain(spec: ParamSpec, value: number): number {
  if (!Number.isFinite(value)) return spec.default;
  const clamped = Math.min(spec.max, Math.max(spec.min, value));
  if (isStepped(spec)) return roundHalfAway(clamped);
  const step = spec.step ?? 0;
  // Snapped from the minimum, never past the maximum. Mirrors nova_params::ParamSpec::clamp.
  if (step > 0) return Math.min(spec.max, spec.min + roundHalfAway((clamped - spec.min) / step) * step);
  if (spec.snap?.length) return nearest(spec.snap, clamped);
  return clamped;
}

/** The entry of `values` nearest to `value`; the lower one on a tie. Same as nova_params. */
function nearest(values: readonly number[], value: number): number {
  let best = value;
  let distance = Infinity;
  for (const candidate of values) {
    if (Math.abs(candidate - value) < distance) {
      best = candidate;
      distance = Math.abs(candidate - value);
    }
  }
  return best;
}

/** `y` at `x` on the polyline through `points` (`x` ascending), flat past either end. */
function interpolate(points: readonly (readonly [number, number])[], x: number): number {
  let previous: readonly [number, number] | undefined;
  for (const point of points) {
    if (x <= point[0]) {
      if (!previous) return point[1];
      const span = point[0] - previous[0];
      return span > 0 ? previous[1] + ((x - previous[0]) / span) * (point[1] - previous[1]) : point[1];
    }
    previous = point;
  }
  return previous ? previous[1] : 0;
}

function curveOf(spec: ParamSpec): readonly (readonly [number, number])[] | undefined {
  return spec.kind === "float" && spec.taper === "curve" && (spec.curve?.length ?? 0) >= 2 ? spec.curve : undefined;
}

/**
 * Where along a control's travel a normalised value sits: the same, or reversed for an
 * `inverted` parameter. Its own inverse, so `setNormalized(controlPosition(spec, travel))`
 * turns a drag position back into a value.
 */
export function controlPosition(spec: ParamSpec, normalized: number): number {
  return spec.inverted ? 1 - normalized : normalized;
}

/** Plain value -> 0..1 control position, applying the taper. */
export function normalize(spec: ParamSpec, plain: number): number {
  const value = clampPlain(spec, plain);
  const span = spec.max - spec.min;
  if (span <= 0) return 0;
  if (spec.kind === "float" && spec.taper === "log" && spec.min > 0) {
    return Math.log(value / spec.min) / Math.log(spec.max / spec.min);
  }
  const curve = curveOf(spec);
  // Value -> position: the points with their axes swapped.
  if (curve)
    return interpolate(
      curve.map(([p, v]) => [v, p] as const),
      value,
    );
  const linear = (value - spec.min) / span;
  if (spec.kind === "float" && spec.taper === "power" && spec.skew > 0) {
    return linear ** spec.skew;
  }
  if (spec.kind === "float" && spec.taper === "symmetric" && spec.skew > 0) {
    const distance = 2 * linear - 1;
    return (1 + Math.sign(distance) * Math.abs(distance) ** spec.skew) / 2;
  }
  return linear;
}

/** 0..1 control position -> plain value. */
export function denormalize(spec: ParamSpec, normalized: number): number {
  const t = Math.min(1, Math.max(0, Number.isFinite(normalized) ? normalized : 0));
  const curve = curveOf(spec);
  let plain: number;
  if (spec.kind === "float" && spec.taper === "log" && spec.min > 0) {
    plain = spec.min * (spec.max / spec.min) ** t;
  } else if (curve) {
    plain = interpolate(curve, t);
  } else if (spec.kind === "float" && spec.taper === "power" && spec.skew > 0) {
    plain = spec.min + t ** (1 / spec.skew) * (spec.max - spec.min);
  } else if (spec.kind === "float" && spec.taper === "symmetric" && spec.skew > 0) {
    const distance = 2 * t - 1;
    const linear = (1 + Math.sign(distance) * Math.abs(distance) ** (1 / spec.skew)) / 2;
    plain = spec.min + linear * (spec.max - spec.min);
  } else {
    plain = spec.min + t * (spec.max - spec.min);
  }
  return clampPlain(spec, plain);
}

function fixed(value: number, digits: number): string {
  // Avoid "-0.0".
  const text = value.toFixed(digits);
  return /^-0(\.0+)?$/.test(text) ? text.slice(1) : text;
}

/** `|value|` rounded to `digits` decimals, as the formatter would print it. */
function shown(value: number, digits: number): number {
  return Number(Math.abs(value).toFixed(digits));
}

function signed(value: number, digits: number): string {
  const text = fixed(value, digits);
  return value > 0 && Number(text) !== 0 ? `+${text}` : text;
}

/** Display text for a plain value. Mirrors nova_params::format_value. */
export function formatValue(spec: ParamSpec, plain: number): string {
  const value = clampPlain(spec, plain);
  const label = spec.labels?.find(([at]) => Math.abs(at - value) < 1e-9);
  if (label) return label[1];
  if (spec.unit === "pan") return formatPan(spec, value);
  if (spec.unit === "note") return noteName(value);
  switch (spec.kind) {
    case "bool":
      return value >= 0.5 ? "On" : "Off";
    case "choice":
      return spec.choices[value] ?? String(value);
    case "int":
      return spec.unit ? `${value} ${spec.unit}` : String(value);
    case "float":
      break;
  }
  switch (spec.unit) {
    case "dB":
      return `${fixed(value, 1)} dB`;
    // Unit and precision switches compare the value as it will be shown (see nova_params).
    case "Hz":
      if (shown(value, 0) >= 1000) return `${fixed(value / 1000, 2)} kHz`;
      return `${fixed(value, shown(value, 1) >= 100 ? 0 : 1)} Hz`;
    case "ms":
      if (shown(value, 0) >= 1000) return `${fixed(value / 1000, 2)} s`;
      return `${fixed(value, shown(value, 1) >= 10 ? 0 : 1)} ms`;
    case "s":
      return `${fixed(value, 2)} s`;
    case "%":
      return `${fixed(value * 100, 0)} %`;
    case "st":
      return `${signed(value, 1)} st`;
    case "":
      return fixed(value, spec.precision);
    default:
      return `${fixed(value, spec.precision)} ${spec.unit}`;
  }
}

/** Parses typed text into a plain value, or returns undefined. Mirrors nova_params::parse_text. */
export function parseText(spec: ParamSpec, text: string): number | undefined {
  const input = text.trim();
  if (!input) return undefined;
  const lower = input.toLowerCase();
  const label = spec.labels?.find(([, text]) => text.toLowerCase() === lower);
  if (label) return clampPlain(spec, label[0]);
  const special = spec.unit === "pan" ? parsePan(spec, lower) : spec.unit === "note" ? parseNote(lower) : undefined;
  if (special !== undefined) return clampPlain(spec, special);
  if (spec.kind === "bool") {
    if (["on", "true", "yes", "1"].includes(lower)) return 1;
    if (["off", "false", "no", "0"].includes(lower)) return 0;
    return undefined;
  }
  if (spec.kind === "choice") {
    const index = spec.choices.findIndex((choice) => choice.toLowerCase() === lower);
    if (index >= 0) return index;
    // Decimal digits only ("1" or "1.0"): Number() would also take "0x1", "1e0" and "".
    if (!/^\d+(\.0*)?$/.test(lower)) return undefined;
    const number = Number(lower);
    return number < spec.choices.length ? number : undefined;
  }
  // Any suffix: it's checked against the unit below, so custom units like ":1" parse too.
  const match = lower.match(/^([-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?)\s*(.*?)\s*$/);
  if (!match) return undefined;
  let value = Number(match[1]);
  const suffix = match[2];
  if (!Number.isFinite(value)) return undefined;
  switch (spec.unit) {
    case "Hz":
      if (suffix === "k" || suffix === "khz") value *= 1000;
      else if (suffix !== "" && suffix !== "hz") return undefined;
      break;
    case "ms":
      if (suffix === "s") value *= 1000;
      else if (suffix !== "" && suffix !== "ms") return undefined;
      break;
    case "s":
      if (suffix === "ms") value /= 1000;
      else if (suffix !== "" && suffix !== "s") return undefined;
      break;
    case "%":
      // "50" and "50 %" both mean half.
      value /= 100;
      if (suffix !== "" && suffix !== "%") return undefined;
      break;
    case "dB":
      if (suffix !== "" && suffix !== "db") return undefined;
      break;
    case "st":
      if (suffix !== "" && suffix !== "st") return undefined;
      break;
    default:
      if (suffix !== "" && suffix !== spec.unit.toLowerCase()) return undefined;
  }
  return clampPlain(spec, value);
}
