//! A control port's value as text, as its description gives it: the label of a value it
//! names (`lv2:scalePoint`), or the number with its unit (`units:unit`).

use super::store::{Node, Store};
use super::world::Port;

const UNITS: &str = "http://lv2plug.in/ns/extensions/units#";
/// `units:unit`, a port's unit.
pub(crate) const UNIT: &str = "http://lv2plug.in/ns/extensions/units#unit";
/// `units:symbol`, a unit's symbol, for one of a plugin's own.
const SYMBOL: &str = "http://lv2plug.in/ns/extensions/units#symbol";

/// The units LV2 defines, by name, and their symbols.
const KNOWN: [(&str, &str); 24] = [
    ("bar", "bars"),
    ("beat", "beats"),
    ("bpm", "BPM"),
    ("cent", "ct"),
    ("cm", "cm"),
    ("coef", ""),
    ("db", "dB"),
    ("degree", "°"),
    ("frame", "frames"),
    ("hz", "Hz"),
    ("inch", "in"),
    ("khz", "kHz"),
    ("km", "km"),
    ("m", "m"),
    ("mhz", "MHz"),
    ("midiNote", ""),
    ("mile", "mi"),
    ("min", "min"),
    ("mm", "mm"),
    ("ms", "ms"),
    ("oct", "oct"),
    ("pc", "%"),
    ("s", "s"),
    ("semitone12TET", "semi"),
];

/// The symbol of `unit` (a unit LV2 defines, or one of the plugin's own with a
/// `units:symbol`); `None` for one without a symbol.
pub(crate) fn symbol(store: &Store, unit: &Node) -> Option<String> {
    let known = unit
        .uri()
        .and_then(|uri| uri.strip_prefix(UNITS))
        .and_then(|name| KNOWN.iter().find(|(known, _)| *known == name))
        .map(|(_, symbol)| (*symbol).to_owned());
    known
        .or_else(|| {
            store
                .object(unit, SYMBOL)
                .and_then(Node::literal)
                .map(str::to_owned)
        })
        .filter(|symbol| !symbol.is_empty())
}

/// What a port or a patch parameter says about its values: the ones it names, its unit,
/// and whether it takes whole values only.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Values<'a> {
    pub(crate) points: &'a [(f32, String)],
    pub(crate) unit: Option<&'a str>,
    pub(crate) stepped: bool,
}

impl<'a> Values<'a> {
    pub(crate) fn of_port(port: &'a Port) -> Self {
        Self {
            points: &port.scale_points,
            unit: port.unit.as_deref(),
            stepped: port.integer || port.toggled || port.enumeration,
        }
    }
}

/// `value` as text: the label of the value it names, else the number with its unit;
/// `None` with neither.
pub(crate) fn text(values: Values<'_>, value: f32) -> Option<String> {
    let named = values.points.iter().find(|(point, _)| {
        if values.stepped {
            point.round() == value.round()
        } else {
            (point - value).abs() <= f32::EPSILON * point.abs().max(1.0)
        }
    });
    if let Some((_, label)) = named {
        return Some(label.clone());
    }
    let unit = values.unit?;
    let number = if values.stepped {
        format!("{value:.0}")
    } else if value.abs() >= 100.0 {
        format!("{value:.1}")
    } else if value.abs() >= 1.0 {
        format!("{value:.2}")
    } else {
        format!("{value:.3}")
    };
    Some(if unit == "%" {
        format!("{number}%")
    } else {
        format!("{number} {unit}")
    })
}

/// The value `text` names: a label it gives a value (in any case), or a number, with or
/// without its unit. `None` for anything else (another unit, say).
pub(crate) fn value(values: Values<'_>, text: &str) -> Option<f32> {
    let text = text.trim();
    if let Some((point, _)) = values
        .points
        .iter()
        .find(|(_, label)| label.trim().eq_ignore_ascii_case(text))
    {
        return Some(*point);
    }
    let number = values
        .unit
        .and_then(|unit| strip_suffix_ignoring_case(text, unit))
        .unwrap_or(text)
        .trim();
    number.parse::<f32>().ok().filter(|value| value.is_finite())
}

fn strip_suffix_ignoring_case<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let at = text.len().checked_sub(suffix.len())?;
    (text.is_char_boundary(at) && text[at..].eq_ignore_ascii_case(suffix)).then(|| &text[..at])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lv2::world::{Direction, PortKind};

    fn port(unit: Option<&str>, scale_points: Vec<(f32, String)>, integer: bool) -> Port {
        Port {
            index: 0,
            symbol: "p".into(),
            name: "P".into(),
            direction: Direction::Input,
            kind: PortKind::Control,
            default: None,
            minimum: None,
            maximum: None,
            toggled: false,
            integer,
            enumeration: false,
            logarithmic: false,
            hidden: false,
            optional: false,
            rate_relative: false,
            sidechain: false,
            designation: None,
            minimum_size: None,
            scale_points,
            unit: unit.map(str::to_owned),
            not_automatic: false,
            group: None,
        }
    }

    #[test]
    fn a_named_value_is_its_label_and_another_its_number_and_unit() {
        let mode = port(
            None,
            vec![(0.0, "Low pass".into()), (1.0, "High pass".into())],
            true,
        );
        let text = |port: &Port, value| text(Values::of_port(port), value);
        assert_eq!(text(&mode, 1.0).as_deref(), Some("High pass"));
        assert_eq!(text(&mode, 0.9).as_deref(), Some("High pass"), "stepped");
        assert_eq!(text(&mode, 2.0), None, "neither named nor with a unit");
        let cutoff = port(Some("Hz"), vec![(1000.0, "Default".into())], false);
        assert_eq!(text(&cutoff, 1000.0).as_deref(), Some("Default"));
        assert_eq!(text(&cutoff, 440.0).as_deref(), Some("440.0 Hz"));
        assert_eq!(text(&cutoff, 2.5).as_deref(), Some("2.50 Hz"));
        let mix = port(Some("%"), Vec::new(), false);
        assert_eq!(text(&mix, 50.0).as_deref(), Some("50.00%"));
    }

    #[test]
    fn text_reads_back_as_the_value_it_names() {
        let mode = port(
            None,
            vec![(0.0, "Low pass".into()), (1.0, "High pass".into())],
            true,
        );
        let value = |port: &Port, text: &str| value(Values::of_port(port), text);
        assert_eq!(
            value(&mode, "high PASS "),
            Some(1.0),
            "a label, in any case"
        );
        assert_eq!(value(&mode, "1"), Some(1.0), "a bare number");
        assert_eq!(value(&mode, "band pass"), None);
        let cutoff = port(Some("Hz"), Vec::new(), false);
        assert_eq!(value(&cutoff, "440.0 Hz"), Some(440.0));
        assert_eq!(value(&cutoff, "440hz"), Some(440.0));
        assert_eq!(value(&cutoff, "2.5"), Some(2.5));
        assert_eq!(value(&cutoff, "2.5 kHz"), None, "another unit");
        assert_eq!(value(&cutoff, "inf"), None);
        let mix = port(Some("%"), Vec::new(), false);
        for shown in [12.5_f32, 50.0, 100.0] {
            let text = text(Values::of_port(&mix), shown).unwrap();
            assert_eq!(value(&mix, &text), Some(shown), "{text}");
        }
    }
}
