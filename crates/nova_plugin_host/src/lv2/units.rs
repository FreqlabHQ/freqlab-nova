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

/// `value` of `port` as text: the label of the value it names, else the number with the
/// port's unit; `None` for a port with neither.
pub(crate) fn text(port: &Port, value: f32) -> Option<String> {
    let named = port.scale_points.iter().find(|(point, _)| {
        if port.integer || port.toggled || port.enumeration {
            point.round() == value.round()
        } else {
            (point - value).abs() <= f32::EPSILON * point.abs().max(1.0)
        }
    });
    if let Some((_, label)) = named {
        return Some(label.clone());
    }
    let unit = port.unit.as_deref()?;
    let number = if port.integer || port.toggled || port.enumeration {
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
        }
    }

    #[test]
    fn a_named_value_is_its_label_and_another_its_number_and_unit() {
        let mode = port(
            None,
            vec![(0.0, "Low pass".into()), (1.0, "High pass".into())],
            true,
        );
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
}
