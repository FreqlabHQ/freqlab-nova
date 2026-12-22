//! Resolving `[[param]]` declarations: defaults, tapers, host IDs and
//! the checks that keep NaN, infinity and out-of-range values out of generated code.

use super::*;

impl NovaManifest {
    pub(super) fn resolve_param(&self, param: &ParamDecl) -> Result<ResolvedParam> {
        let label = format!("param {:?}", param.key);
        let (min, max) = match param.kind {
            ParamKindDecl::Bool => (0.0, 1.0),
            ParamKindDecl::Choice => {
                if param.choices.len() < 2 {
                    return Err(invalid(&label, "choice params need at least two choices"));
                }
                (0.0, (param.choices.len() - 1) as f64)
            }
            ParamKindDecl::Float | ParamKindDecl::Int => {
                // A curve's end points are its range.
                let from_curve = param
                    .curve
                    .as_ref()
                    .and_then(|points| Some([points.first()?[1], points.last()?[1]]));
                let [min, max] = param
                    .range
                    .or(from_curve)
                    .ok_or_else(|| invalid(&label, "range = [min, max] is required"))?;
                if !(min.is_finite() && max.is_finite() && min < max) {
                    return Err(invalid(&label, "range must be finite with min < max"));
                }
                if param.kind == ParamKindDecl::Int && (min.fract() != 0.0 || max.fract() != 0.0) {
                    return Err(invalid(&label, "int ranges must be whole numbers"));
                }
                (min, max)
            }
        };
        if param.kind != ParamKindDecl::Choice && !param.choices.is_empty() {
            return Err(invalid(&label, "choices are only for kind = \"choice\""));
        }
        if param.taper == TaperDecl::Log && min <= 0.0 {
            return Err(invalid(&label, "a log taper needs min > 0"));
        }
        if param.taper != TaperDecl::Linear && param.kind != ParamKindDecl::Float {
            return Err(invalid(&label, "tapers apply to float params only"));
        }
        let mut taper = param.taper;
        if param
            .skew
            .is_some_and(|skew| !(skew > 0.0 && skew.is_finite()))
        {
            // Even where the taper ignores it: NaN/inf would reach the generated code.
            return Err(invalid(&label, "skew must be a finite number > 0"));
        }
        if param
            .smoothing_ms
            .is_some_and(|ms| !(ms.is_finite() && ms >= 0.0))
        {
            return Err(invalid(&label, "smoothing_ms must be a finite number >= 0"));
        }
        let mut skew = param.skew.unwrap_or(1.0);
        if matches!(taper, TaperDecl::Power | TaperDecl::Symmetric)
            && !(skew > 0.0 && skew.is_finite())
        {
            return Err(invalid(&label, "skew must be > 0"));
        }
        if let Some(center) = param.center {
            if param.kind != ParamKindDecl::Float {
                return Err(invalid(&label, "center applies to float params only"));
            }
            if param.skew.is_some() || !matches!(taper, TaperDecl::Linear | TaperDecl::Power) {
                return Err(invalid(
                    &label,
                    "center sets a power taper's skew; leave out taper and skew",
                ));
            }
            if !(center > min && center < max) {
                return Err(invalid(
                    &label,
                    format_args!("center {center} must be inside ({min}, {max})"),
                ));
            }
            taper = TaperDecl::Power;
            skew = 0.5_f64.ln() / ((center - min) / (max - min)).ln();
            // A centre within rounding of either end has no usable exponent.
            if !(skew > 0.0 && skew.is_finite()) {
                return Err(invalid(
                    &label,
                    format_args!("center {center} is too close to an end of ({min}, {max})"),
                ));
            }
        }
        let curve = match &param.curve {
            None => Vec::new(),
            Some(points) => {
                resolve_curve(&label, param, points, min, max)?;
                taper = TaperDecl::Curve;
                points.iter().map(|&[p, v]| (p, v)).collect()
            }
        };
        if taper == TaperDecl::Curve && curve.is_empty() {
            return Err(invalid(
                &label,
                "taper = \"curve\" needs curve = [[0, min], ..., [1, max]]",
            ));
        }
        let step = param.step.unwrap_or(0.0);
        if param.step.is_some() {
            if param.kind != ParamKindDecl::Float {
                return Err(invalid(
                    &label,
                    "step applies to float params (ints already step by 1)",
                ));
            }
            if !(step > 0.0 && step.is_finite() && step <= max - min) {
                return Err(invalid(&label, "step must be > 0 and at most the range"));
            }
        }
        let default = param.default.unwrap_or(if param.snap.is_empty() {
            min
        } else {
            param.snap[0]
        });
        if !(min..=max).contains(&default) {
            return Err(invalid(
                &label,
                format_args!("default {default} is outside [{min}, {max}]"),
            ));
        }
        if param.kind != ParamKindDecl::Float && default.fract() != 0.0 {
            return Err(invalid(
                &label,
                format_args!(
                    "default {default} must be a whole number (int, bool and choice params step by 1)"
                ),
            ));
        }
        if !param.snap.is_empty() {
            resolve_snap(&label, param, min, max, default)?;
        }
        if param.smoothing == Smoothing::Multiplicative && min <= 0.0 {
            return Err(invalid(
                &label,
                "multiplicative smoothing moves in ratios, so it needs min > 0",
            ));
        }
        Ok(ResolvedParam {
            key: param.key.clone(),
            id: match param.host_id {
                Some(id) if id > nova_params::PARAM_ID_MASK => {
                    return Err(invalid(
                        &label,
                        "host_id must be at most 0x7fffffff (VST3 hides higher IDs)",
                    ));
                }
                Some(id) => id,
                None => param_id(&param.key),
            },
            name: param.name.clone().unwrap_or_else(|| title_case(&param.key)),
            kind: param.kind,
            min,
            max,
            default,
            unit: param.unit.clone(),
            taper,
            skew,
            step,
            snap: param.snap.clone(),
            curve,
            custom_text: param.custom_text,
            precision: param.precision.unwrap_or(2),
            choices: param.choices.clone(),
            group: param.group.clone(),
            automatable: param.automatable && !param.readonly,
            hidden: param.hidden,
            bypass: false,
            polyphonic: param.polyphonic,
            smoothing: param.smoothing,
            inverted: param.inverted,
            readonly: param.readonly,
            reversed: param.reversed,
            meta: param.meta,
            hide_in_generic_ui: param.hide_in_generic_ui,
            choice_keys: param.choice_keys.clone(),
            short_name: param.short_name.clone().unwrap_or_default(),
            role: param
                .role
                .as_deref()
                .and_then(nova_params::ParamRole::from_name),
            vst3_old_ids: param.vst3_old_ids.clone(),
            labels: {
                let mut labels = Vec::new();
                for (value, text) in &param.labels {
                    let value: f64 = value
                        .trim()
                        .parse()
                        .ok()
                        .filter(|value: &f64| value.is_finite())
                        .ok_or_else(|| {
                            invalid(
                                &label,
                                format_args!("label key {value:?} is not a finite number"),
                            )
                        })?;
                    labels.push((value, text.clone()));
                }
                labels.sort_by(|a, b| a.0.total_cmp(&b.0));
                labels
            },
            smoothing_ms: param
                .smoothing_ms
                .unwrap_or(if param.kind == ParamKindDecl::Float {
                    10.0
                } else {
                    0.0
                }),
        })
    }

    /// Every parameter including the automatic bypass, in declaration order (bypass last).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`](crate::Error::Invalid), naming the parameter, when its numbers don't
    /// resolve (a missing or non-finite range, a default outside it, a taper, `center`,
    /// `curve`, `step` or `snap` its kind or range doesn't allow, a `host_id` above
    /// `0x7fffffff`, a label key that isn't a number) or two parameters, the bypass included,
    /// end up with one host ID.
    pub fn resolved_params(&self) -> Result<Vec<ResolvedParam>> {
        let mut params = self
            .params
            .iter()
            .map(|param| self.resolve_param(param))
            .collect::<Result<Vec<_>>>()?;
        params.push(ResolvedParam {
            key: BYPASS_KEY.to_string(),
            id: param_id(BYPASS_KEY),
            name: "Bypass".to_string(),
            kind: ParamKindDecl::Bool,
            min: 0.0,
            max: 1.0,
            default: 0.0,
            unit: String::new(),
            taper: TaperDecl::Linear,
            skew: 1.0,
            step: 0.0,
            snap: Vec::new(),
            curve: Vec::new(),
            custom_text: false,
            precision: 0,
            choices: Vec::new(),
            group: String::new(),
            automatable: true,
            hidden: false,
            bypass: true,
            polyphonic: false,
            smoothing_ms: 0.0,
            smoothing: Smoothing::Exponential,
            inverted: false,
            readonly: false,
            reversed: false,
            meta: false,
            hide_in_generic_ui: false,
            choice_keys: Vec::new(),
            short_name: String::new(),
            role: None,
            vst3_old_ids: Vec::new(),
            labels: Vec::new(),
        });
        // Explicit host IDs (or a rare hash collision) mustn't give two parameters one ID.
        for (index, param) in params.iter().enumerate() {
            if let Some(other) = params[..index].iter().find(|other| other.id == param.id) {
                return Err(invalid(
                    format_args!("param {:?}", param.key),
                    format_args!(
                        "has the same host ID as param {:?} (0x{:08x})",
                        other.key, param.id
                    ),
                ));
            }
        }
        Ok(params)
    }
}

/// Checks a `curve`: float only, instead of taper/skew/center, from `[0, min]` to
/// `[1, max]` with both coordinates rising, so the mapping has an inverse.
fn resolve_curve(
    label: &str,
    param: &ParamDecl,
    points: &[[f64; 2]],
    min: f64,
    max: f64,
) -> Result<()> {
    if param.kind != ParamKindDecl::Float {
        return Err(invalid(label, "curve applies to float params only"));
    }
    if param.skew.is_some()
        || param.center.is_some()
        || !matches!(param.taper, TaperDecl::Linear | TaperDecl::Curve)
    {
        return Err(invalid(
            label,
            "curve sets the taper; leave out taper, skew and center",
        ));
    }
    if points.len() < 2 || points.len() > MAX_PARAM_POINTS {
        return Err(invalid(
            label,
            format_args!("curve needs 2 to {MAX_PARAM_POINTS} points"),
        ));
    }
    if points.iter().flatten().any(|value| !value.is_finite()) {
        return Err(invalid(label, "curve points must be finite"));
    }
    let (first, last) = (points[0], points[points.len() - 1]);
    if first[0] != 0.0 || last[0] != 1.0 {
        return Err(invalid(label, "curve positions must run from 0 to 1"));
    }
    if first[1] != min || last[1] != max {
        return Err(invalid(
            label,
            format_args!("curve values must run from the range's min to its max ({min} to {max})"),
        ));
    }
    if points
        .windows(2)
        .any(|pair| !(pair[1][0] > pair[0][0] && pair[1][1] > pair[0][1]))
    {
        return Err(invalid(
            label,
            "curve points must rise in both position and value (the editor and hosts map both ways)",
        ));
    }
    Ok(())
}

/// Checks a `snap` list: float only, not with `step`, ascending inside the range, with
/// the default among the values.
fn resolve_snap(label: &str, param: &ParamDecl, min: f64, max: f64, default: f64) -> Result<()> {
    let snap = &param.snap;
    if param.kind != ParamKindDecl::Float {
        return Err(invalid(label, "snap applies to float params only"));
    }
    if param.step.is_some() {
        return Err(invalid(label, "use step or snap, not both"));
    }
    if snap.len() > MAX_PARAM_POINTS {
        return Err(invalid(
            label,
            format_args!("snap takes at most {MAX_PARAM_POINTS} values"),
        ));
    }
    if snap
        .iter()
        .any(|value| !(value.is_finite() && (min..=max).contains(value)))
    {
        return Err(invalid(
            label,
            format_args!("snap values must be finite and inside [{min}, {max}]"),
        ));
    }
    if snap.windows(2).any(|pair| pair[1] <= pair[0]) {
        return Err(invalid(label, "snap values must be ascending"));
    }
    if !snap.contains(&default) {
        return Err(invalid(
            label,
            format_args!("default {default} must be one of the snap values"),
        ));
    }
    Ok(())
}
