// Easing curves for editor animation (Robert Penner's set): each maps
// progress 0..1 to eased progress, with f(0) = 0 and f(1) = 1. Back and elastic curves
// leave 0..1 on the way. For a tween you step yourself in a frame callback:
//
//   const t = Math.min(1, elapsed / duration);
//   element.style.opacity = String(lerp(from, to, easing.cubicOut(t)));
//
// Don't ease audio-rate data (meters, spectra).

/** Maps progress 0..1 to eased progress. */
export type Easing = (t: number) => number;

const { PI, sin, cos, sqrt, pow } = Math;

/** An ease-out from its ease-in: the same curve run backwards. */
const out =
  (ease: Easing): Easing =>
  (t) =>
    1 - ease(1 - t);
/** An ease-in-out from its ease-in: the curve up to the middle, mirrored after it. */
const inOut =
  (ease: Easing): Easing =>
  (t) =>
    t < 0.5 ? ease(t * 2) / 2 : 1 - ease(2 - t * 2) / 2;

const power =
  (exponent: number): Easing =>
  (t) =>
    pow(t, exponent);
const sineIn: Easing = (t) => 1 - cos((t * PI) / 2);
const circularIn: Easing = (t) => 1 - sqrt(1 - Math.min(1, t * t));
const exponentialIn: Easing = (t) => (t <= 0 ? 0 : pow(2, 10 * (t - 1)));
const BACK = 1.70158;
const backIn: Easing = (t) => t * t * ((BACK + 1) * t - BACK);
const elasticIn: Easing = (t) => (t <= 0 ? 0 : t >= 1 ? 1 : -pow(2, 10 * (t - 1)) * sin(((t - 1.075) * 2 * PI) / 0.3));
const bounceOut: Easing = (t) => {
  const n = 7.5625;
  const d = 2.75;
  if (t < 1 / d) return n * t * t;
  if (t < 2 / d) return n * (t - 1.5 / d) ** 2 + 0.75;
  if (t < 2.5 / d) return n * (t - 2.25 / d) ** 2 + 0.9375;
  return n * (t - 2.625 / d) ** 2 + 0.984375;
};
const bounceIn = out(bounceOut);

const linear: Easing = (t) => t;

/** The easing curves, by name: `easing.cubicOut(t)`. `In` starts slow, `Out` ends slow,
 * `InOut` does both. */
export const easing = {
  linear,
  /** `t²`: starts slow. */
  quadraticIn: power(2),
  quadraticOut: out(power(2)),
  quadraticInOut: inOut(power(2)),
  /** `t³`: starts slow. */
  cubicIn: power(3),
  cubicOut: out(power(3)),
  cubicInOut: inOut(power(3)),
  /** `t⁴`: starts slow. */
  quarticIn: power(4),
  quarticOut: out(power(4)),
  quarticInOut: inOut(power(4)),
  /** `t⁵`: starts slow. */
  quinticIn: power(5),
  quinticOut: out(power(5)),
  quinticInOut: inOut(power(5)),
  /** A quarter of a cosine: starts slow. */
  sineIn,
  sineOut: out(sineIn),
  sineInOut: inOut(sineIn),
  /** A quarter circle: starts slow and is steepest at the end. */
  circularIn,
  circularOut: out(circularIn),
  circularInOut: inOut(circularIn),
  /** `2^(10(t − 1))`: stays near 0, then rises steeply. */
  exponentialIn,
  exponentialOut: out(exponentialIn),
  exponentialInOut: inOut(exponentialIn),
  /** Pulls back below 0 before moving. */
  backIn,
  /** Overshoots 1 and settles. */
  backOut: out(backIn),
  /** Pulls back below 0, then overshoots 1 and settles. */
  backInOut: inOut(backIn),
  /** Rings with growing swings, then snaps to 1. */
  elasticIn,
  /** Shoots past 1 and rings down. */
  elasticOut: out(elasticIn),
  /** Rings with growing swings up to the middle, then shoots past 1 and rings down. */
  elasticInOut: inOut(elasticIn),
  /** Bounces off 0 with growing hops, then rises to 1. */
  bounceIn,
  /** Drops to 1 and bounces like a ball. */
  bounceOut,
  /** Bounces off 0 up to the middle, then drops to 1 and bounces. */
  bounceInOut: inOut(bounceIn),
} as const satisfies Record<string, Easing>;

/** The name of a curve in `easing`. */
export type EasingName = keyof typeof easing;

/** A power curve with any exponent: above 1 starts slow, below 1 starts fast. Progress
 * outside 0..1 is clamped. */
export function powCurve(t: number, exponent: number): number {
  return pow(Math.min(1, Math.max(0, t)), exponent);
}

/** `from` to `to` by `t` (0 gives `from`, 1 gives `to`). */
export function lerp(from: number, to: number, t: number): number {
  return from + (to - from) * t;
}
