//! Parameter descriptions, generated from plugin.toml by nova_codegen.

use serde::Deserialize;

use crate::ParamRole;

/// What a parameter's value is. Every kind is carried as an `f64` plain value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ParamKind {
    /// Continuous between `min` and `max`.
    Float,
    /// Whole numbers from `min` to `max`.
    Int,
    /// 0 (off) or 1 (on).
    Bool,
    /// An index into [`ParamSpec::choices`], from 0 (a choice's `min`).
    Choice,
}

/// How a float parameter's range is spread over a control's travel (and over the host's
/// 0..1 value).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Taper {
    /// Equal value per distance.
    Linear,
    /// Logarithmic; needs `min > 0`. Typical for frequency.
    Log,
    /// `normalized = linear ^ skew`.
    Power,
    /// Bipolar: `skew` applied outward from the middle of the range, the same both ways.
    Symmetric,
    /// Piecewise linear through [`ParamSpec::curve`]'s `(position, value)` points: any
    /// monotonic mapping, declared in plugin.toml so the editor computes the same one.
    Curve,
}

/// How [`crate::ParamSmoother`] moves a parameter to a new value over `smoothing_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Smoothing {
    /// One-pole: `smoothing_ms` is the time constant (log-domain for log tapers).
    #[default]
    Exponential,
    /// Reaches each new value in exactly `smoothing_ms`, in equal steps.
    Linear,
    /// Reaches each new value in exactly `smoothing_ms`, in equal ratios: even in octaves
    /// or decibels. Positive values only.
    Multiplicative,
}

/// One parameter. Values are plain: what the DSP uses (dB, Hz, ms, 0..1 fractions, indices).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamSpec {
    /// Permanent string key. Never rename after release.
    pub key: &'static str,
    /// FNV-1a hash of `key`, tracked in the checked-in registry (params.lock).
    pub id: u32,
    /// The name hosts and the editor show.
    pub name: &'static str,
    /// Float, int, bool or choice.
    pub kind: ParamKind,
    /// Smallest plain value.
    pub min: f64,
    /// Largest plain value.
    pub max: f64,
    /// Plain value of a new instance, and what a non-finite value is replaced with.
    pub default: f64,
    /// Unit shown after the value (`"dB"`, `"Hz"`, `"%"`); empty for none. Some units
    /// change how the value is formatted ([`format_value`](crate::format_value)).
    pub unit: &'static str,
    /// How the range maps to control positions and the host's 0..1 value.
    pub taper: Taper,
    /// The exponent of [`Taper::Power`] and [`Taper::Symmetric`]; 1 is linear.
    pub skew: f64,
    /// Float values snap to `min + k × step`; 0 is continuous.
    pub step: f64,
    /// Float values snap to the nearest of these (ascending; empty is no snapping): a
    /// declared list of legal values.
    pub snap: &'static [f64],
    /// `(position, value)` points for [`Taper::Curve`], both ascending, from `(0, min)`
    /// to `(1, max)`.
    pub curve: &'static [(f64, f64)],
    /// The plugin formats and parses this parameter's text (`Dsp::format_param`).
    pub custom_text: bool,
    /// Decimals in the value's text.
    pub precision: u8,
    /// A choice parameter's names, in index order; empty for other kinds.
    pub choices: &'static [&'static str],
    /// The group hosts list the parameter under (`/` separates nested groups); empty
    /// for none.
    pub group: &'static str,
    /// Whether hosts may automate it.
    pub automatable: bool,
    /// Kept out of the host's parameter lists (it still saves and automates).
    pub hidden: bool,
    /// The plugin's bypass parameter: Nova crossfades to the dry signal while it is on,
    /// and hosts are told which parameter it is. At most one.
    pub bypass: bool,
    /// Per-note (polyphonic) modulation. CLAP only: other formats ignore it.
    pub polyphonic: bool,
    /// Smoothing time the DSP should use for this parameter, in milliseconds.
    pub smoothing_ms: f32,
    /// How `Block::smoothed` moves over `smoothing_ms`.
    pub smoothing: Smoothing,
    /// Controls show the range reversed: maximum at the left or bottom. Only the editor's
    /// controls follow it; no plugin format Nova builds carries it to the host.
    pub inverted: bool,
    /// An output the DSP writes (a meter, gain reduction): hosts read it, never set it.
    pub readonly: bool,
    /// The host's value runs the other way: normalised 0 is `max`, and a stepped
    /// parameter's host value is `max + min - plain`. Applied in
    /// [`to_host`](Self::to_host) and [`from_host`](Self::from_host) only: plain values,
    /// the editor's control positions and the state are unchanged.
    pub reversed: bool,
    /// Changing it changes other parameters (AU `IsGlobalMeta`, the VST3 and AAX meta
    /// flags), reported to wrappers through Nova's parameter-info extension.
    pub meta: bool,
    /// Left out of generic editors (a host's own controls for the plugin).
    pub hide_in_generic_ui: bool,
    /// Stable keys for `choices` (one each, or empty): the state saves them so reordered
    /// choices load as the same choice.
    pub choice_keys: &'static [&'static str],
    /// Text shown for exact values instead of the number (`-60 → "-inf"`), and parsed back.
    pub labels: &'static [(f64, &'static str)],
    /// A shorter name for hosts with little room (VST3 short title, AAX's short names);
    /// empty for none.
    pub short_name: &'static str,
    /// What the parameter is to a host that can act on it (VST3
    /// `IParameterFunctionName`).
    pub role: Option<ParamRole>,
    /// VST3 parameter IDs this parameter had in the plugins this one replaces (VST3
    /// `IRemapParamID`; plugin.toml `vst3_old_ids`); empty for none.
    pub vst3_old_ids: &'static [u32],
    /// What a host meter shows for this read-only parameter (plugin.toml `meter`); `None`
    /// when it is no meter.
    pub meter: Option<crate::MeterKind>,
}

/// The part of a parameter that maps values to 0..1 control positions: its kind, range
/// and taper. Every [`ParamSpec`] has one ([`ParamSpec::travel`]); tools that read
/// plugin.toml without building specs (the DAW exporters) make their own, so the mapping
/// is computed in one place.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Travel<'a> {
    /// As [`ParamSpec::kind`]: tapers apply to floats only.
    pub kind: ParamKind,
    /// As [`ParamSpec::min`].
    pub min: f64,
    /// As [`ParamSpec::max`].
    pub max: f64,
    /// As [`ParamSpec::taper`].
    pub taper: Taper,
    /// As [`ParamSpec::skew`].
    pub skew: f64,
    /// `(position, value)` points for [`Taper::Curve`].
    pub curve: &'a [(f64, f64)],
}

impl Travel<'_> {
    fn is_curve(&self) -> bool {
        self.kind == ParamKind::Float && self.taper == Taper::Curve && self.curve.len() >= 2
    }

    /// A value inside the range -> 0..1 position. Doesn't clamp or snap
    /// ([`ParamSpec::normalize`] does).
    pub fn normalize(&self, value: f64) -> f64 {
        let span = self.max - self.min;
        if span <= 0.0 {
            return 0.0;
        }
        if self.kind == ParamKind::Float && self.taper == Taper::Log && self.min > 0.0 {
            return (value / self.min).ln() / (self.max / self.min).ln();
        }
        if self.is_curve() {
            // Value -> position: interpolate the points with the axes swapped.
            return interpolate(self.curve.iter().map(|&(p, v)| (v, p)), value);
        }
        let linear = (value - self.min) / span;
        if self.kind == ParamKind::Float && self.skew > 0.0 {
            match self.taper {
                Taper::Power => return linear.powf(self.skew),
                Taper::Symmetric => {
                    let distance = 2.0 * linear - 1.0;
                    return (1.0 + distance.abs().powf(self.skew).copysign(distance)) / 2.0;
                }
                _ => {}
            }
        }
        linear
    }

    /// 0..1 position (clamped; not finite reads as 0) -> value, before any snapping.
    pub fn denormalize(&self, normalized: f64) -> f64 {
        let t = if normalized.is_finite() {
            normalized.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if self.kind == ParamKind::Float && self.taper == Taper::Log && self.min > 0.0 {
            self.min * (self.max / self.min).powf(t)
        } else if self.is_curve() {
            interpolate(self.curve.iter().copied(), t)
        } else if self.kind == ParamKind::Float && self.taper == Taper::Power && self.skew > 0.0 {
            self.min + t.powf(1.0 / self.skew) * (self.max - self.min)
        } else if self.kind == ParamKind::Float && self.taper == Taper::Symmetric && self.skew > 0.0
        {
            let distance = 2.0 * t - 1.0;
            let linear = (1.0 + distance.abs().powf(1.0 / self.skew).copysign(distance)) / 2.0;
            self.min + linear * (self.max - self.min)
        } else {
            self.min + t * (self.max - self.min)
        }
    }
}

impl ParamSpec {
    /// A parameter with Nova's defaults for everything but its range: named after its
    /// key, linear, no unit, automatable, not smoothed. For hand-written specs in tests;
    /// plugins get theirs from plugin.toml. Change fields with `..ParamSpec::new(...)`.
    pub const fn new(key: &'static str, kind: ParamKind, min: f64, max: f64, default: f64) -> Self {
        Self {
            key,
            id: param_id(key),
            name: key,
            kind,
            min,
            max,
            default,
            unit: "",
            taper: Taper::Linear,
            skew: 1.0,
            step: 0.0,
            snap: &[],
            curve: &[],
            custom_text: false,
            precision: 2,
            choices: &[],
            group: "",
            automatable: true,
            hidden: false,
            bypass: false,
            polyphonic: false,
            smoothing_ms: 0.0,
            smoothing: Smoothing::Exponential,
            inverted: false,
            readonly: false,
            reversed: false,
            meta: false,
            hide_in_generic_ui: false,
            choice_keys: &[],
            labels: &[],
            short_name: "",
            role: None,
            vst3_old_ids: &[],
            meter: None,
        }
    }

    /// Whether the value moves in whole steps: every kind but float.
    pub const fn is_stepped(&self) -> bool {
        !matches!(self.kind, ParamKind::Float)
    }

    /// Continuous parameters use a 0..1 host domain so the taper applies in every format;
    /// stepped ones use their plain integer range so hosts show discrete steps.
    pub const fn host_range(&self) -> (f64, f64) {
        if self.is_stepped() {
            (self.min, self.max)
        } else {
            (0.0, 1.0)
        }
    }

    /// Steps between `min` and `max` for a stepped parameter (a bool has 1); 0 for a
    /// float, as VST3 counts them.
    pub fn step_count(&self) -> u32 {
        if self.is_stepped() {
            (self.max - self.min).round().max(0.0) as u32
        } else {
            0
        }
    }

    /// `value` as a legal plain value: inside the range, rounded for stepped kinds,
    /// snapped to `step` or `snap`. NaN and infinities become the default.
    pub fn clamp(&self, value: f64) -> f64 {
        if !value.is_finite() {
            return self.default;
        }
        // max/min, not clamp: a hand-built spec with min > max mustn't panic on the audio
        // thread.
        let clamped = value.max(self.min).min(self.max);
        if self.is_stepped() {
            clamped.round()
        } else if self.step > 0.0 {
            // Snapped from the minimum; the snapped value can't pass the maximum.
            (self.min + ((clamped - self.min) / self.step).round() * self.step).min(self.max)
        } else if !self.snap.is_empty() {
            nearest(self.snap, clamped)
        } else {
            clamped
        }
    }

    /// How the control's travel maps to values: kind, range and taper.
    pub fn travel(&self) -> Travel<'static> {
        Travel {
            kind: self.kind,
            min: self.min,
            max: self.max,
            taper: self.taper,
            skew: self.skew,
            curve: self.curve,
        }
    }

    /// Plain value -> 0..1 control position, applying the taper.
    pub fn normalize(&self, plain: f64) -> f64 {
        self.travel().normalize(self.clamp(plain))
    }

    /// 0..1 control position -> plain value.
    pub fn denormalize(&self, normalized: f64) -> f64 {
        self.clamp(self.travel().denormalize(normalized))
    }

    /// Plain value -> the host's value: 0..1 along the taper for floats, the plain
    /// number for stepped kinds ([`host_range`](Self::host_range)), flipped when
    /// [`reversed`](Self::reversed).
    pub fn to_host(&self, plain: f64) -> f64 {
        match (self.is_stepped(), self.reversed) {
            (true, false) => self.clamp(plain),
            (true, true) => self.max + self.min - self.clamp(plain),
            (false, false) => self.normalize(plain),
            (false, true) => 1.0 - self.normalize(plain),
        }
    }

    /// The host's value -> plain value (clamped and snapped); the inverse of
    /// [`to_host`](Self::to_host).
    pub fn from_host(&self, host: f64) -> f64 {
        match (self.is_stepped(), self.reversed) {
            (true, false) => self.clamp(host),
            (true, true) => self.clamp(self.max + self.min - host),
            (false, false) => self.denormalize(host),
            (false, true) => self.denormalize(1.0 - host),
        }
    }

    /// The value one step above `plain`: a stepped parameter's next integer, the next `step`
    /// or `snap` value, else 1% of the control's travel (0.1% `finer`), as the editor's
    /// arrow keys move. Clamped to the range.
    pub fn next_step(&self, plain: f64, finer: bool) -> f64 {
        self.step_by(plain, 1.0, finer)
    }

    /// The value one step below `plain`; see [`next_step`](Self::next_step).
    pub fn previous_step(&self, plain: f64, finer: bool) -> f64 {
        self.step_by(plain, -1.0, finer)
    }

    fn step_by(&self, plain: f64, direction: f64, finer: bool) -> f64 {
        let value = self.clamp(plain);
        if self.is_stepped() {
            return self.clamp(value + direction);
        }
        if self.step > 0.0 {
            return self.clamp(value + direction * self.step);
        }
        if !self.snap.is_empty() {
            let next = if direction > 0.0 {
                self.snap
                    .iter()
                    .copied()
                    .filter(|&v| v > value)
                    .reduce(f64::min)
            } else {
                self.snap
                    .iter()
                    .copied()
                    .filter(|&v| v < value)
                    .reduce(f64::max)
            };
            return next.map_or(value, |next| self.clamp(next));
        }
        let amount = if finer { 0.001 } else { 0.01 };
        self.denormalize(self.normalize(value) + direction * amount)
    }

    /// `plain` moved by `amount` in host units (CLAP modulation: a fraction of the range
    /// for continuous parameters, steps for stepped ones), clamped to the range. NaN
    /// amounts leave `plain` as it is.
    pub fn offset_host(&self, plain: f64, amount: f64) -> f64 {
        if amount == 0.0 || !amount.is_finite() {
            return plain;
        }
        let (min, max) = self.host_range();
        self.from_host((self.to_host(plain) + amount).clamp(min, max))
    }
}

/// The entry of `values` (ascending, not empty) nearest to `value`; the lower one on a tie.
fn nearest(values: &[f64], value: f64) -> f64 {
    let mut best = values[0];
    for &candidate in &values[1..] {
        if (candidate - value).abs() < (best - value).abs() {
            best = candidate;
        }
    }
    best
}

/// `y` at `x` on the polyline through `points` (`x` ascending), held flat past either end.
fn interpolate(points: impl Iterator<Item = (f64, f64)>, x: f64) -> f64 {
    let mut previous: Option<(f64, f64)> = None;
    for (px, py) in points {
        match previous {
            None if x <= px => return py,
            Some((qx, qy)) if x <= px => {
                let span = px - qx;
                return if span > 0.0 {
                    qy + (x - qx) / span * (py - qy)
                } else {
                    py
                };
            }
            _ => previous = Some((px, py)),
        }
    }
    previous.map_or(0.0, |(_, y)| y)
}

/// The host ID of a parameter: FNV-1a 32-bit of its key with the top bit cleared. VST3
/// reserves IDs above 0x7fffffff, and clap-wrapper passes CLAP IDs through to VST3
/// unchanged, so every format gets the same 31-bit ID.
pub const fn param_id(key: &str) -> u32 {
    fnv1a_32(key) & PARAM_ID_MASK
}

/// Parameter IDs fit in 31 bits (see [`param_id`]).
pub const PARAM_ID_MASK: u32 = 0x7fff_ffff;

/// FNV-1a 32-bit: the hash behind parameter IDs, signal IDs and message tags.
pub const fn fnv1a_32(key: &str) -> u32 {
    fnv1a_32_bytes(key.as_bytes())
}

/// [`fnv1a_32`] over bytes.
pub const fn fnv1a_32_bytes(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    let mut index = 0;
    while index < bytes.len() {
        hash ^= bytes[index] as u32;
        hash = hash.wrapping_mul(0x0100_0193);
        index += 1;
    }
    hash
}

/// FNV-1a 64-bit: the hash behind build fingerprints.
pub const fn fnv1a_64(bytes: &[u8]) -> u64 {
    fnv1a_64_extend(0xcbf2_9ce4_8422_2325, bytes)
}

/// Carries a [`fnv1a_64`] hash on over more bytes: hashing two slices in turn gives the
/// hash of their concatenation.
pub const fn fnv1a_64_extend(mut hash: u64, bytes: &[u8]) -> u64 {
    let mut index = 0;
    while index < bytes.len() {
        hash ^= bytes[index] as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        index += 1;
    }
    hash
}

/// The bypass parameter every Nova plugin gets, added by code generation.
pub const BYPASS_KEY: &str = "bypass";
