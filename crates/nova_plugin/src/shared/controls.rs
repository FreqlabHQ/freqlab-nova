//! Where the open editor draws each parameter's control, so a host can ask which parameter
//! is under a point (VST3 `IParameterFinder`). The page reports the rectangles of its
//! `data-nova-param` elements whenever they move (`nova.param.layout`); the host's question
//! is answered here without waiting for the page, which can't answer synchronously.

use parking_lot::Mutex;

/// One control's box in CSS pixels, relative to the editor's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ControlRect {
    pub(crate) id: u32,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

impl ControlRect {
    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }
}

#[derive(Default)]
struct Layout {
    /// Host units per CSS pixel: 1 on macOS (points), the device pixel ratio on Windows.
    host_scale: f64,
    controls: Vec<ControlRect>,
}

/// The latest layout the page reported; empty while no editor is open.
#[derive(Default)]
pub(crate) struct ControlMap {
    layout: Mutex<Layout>,
}

impl ControlMap {
    /// Replaces the layout. Boxes with a non-finite or empty size are dropped, and a
    /// `host_scale` that isn't a positive number counts as 1.
    #[cfg(any(feature = "editor", test))]
    pub(crate) fn set(&self, host_scale: f64, controls: Vec<ControlRect>) {
        let host_scale = if host_scale.is_finite() && host_scale > 0.0 {
            host_scale
        } else {
            1.0
        };
        let controls = controls
            .into_iter()
            .filter(|c| {
                [c.x, c.y, c.width, c.height].iter().all(|v| v.is_finite())
                    && c.width > 0.0
                    && c.height > 0.0
            })
            .collect();
        *self.layout.lock() = Layout {
            host_scale,
            controls,
        };
    }

    #[cfg(any(feature = "editor", test))]
    pub(crate) fn clear(&self) {
        self.layout.lock().controls.clear();
    }

    /// The parameter whose control contains `(x, y)` in host units. Where controls overlap
    /// (a knob inside a labelled row), the smallest box wins; between equal boxes, the one
    /// reported last, which is later in the page and drawn on top.
    pub(crate) fn param_at(&self, x: i32, y: i32) -> Option<u32> {
        let layout = self.layout.lock();
        let (x, y) = (
            f64::from(x) / layout.host_scale,
            f64::from(y) / layout.host_scale,
        );
        layout
            .controls
            .iter()
            .rev()
            .filter(|c| c.contains(x, y))
            .min_by(|a, b| (a.width * a.height).total_cmp(&(b.width * b.height)))
            .map(|c| c.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(id: u32, x: f64, y: f64, width: f64, height: f64) -> ControlRect {
        ControlRect {
            id,
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn a_point_finds_the_control_under_it() {
        let map = ControlMap::default();
        map.set(
            1.0,
            vec![
                rect(7, 10.0, 10.0, 50.0, 50.0),
                rect(9, 100.0, 10.0, 50.0, 50.0),
            ],
        );
        assert_eq!(map.param_at(30, 30), Some(7));
        assert_eq!(map.param_at(120, 59), Some(9));
        assert_eq!(map.param_at(80, 30), None);
        // The right and bottom edges belong to the next pixel.
        assert_eq!(map.param_at(60, 30), None);
    }

    #[test]
    fn the_smallest_overlapping_control_wins_and_ties_go_to_the_last() {
        let map = ControlMap::default();
        map.set(
            1.0,
            vec![
                rect(1, 0.0, 0.0, 200.0, 40.0),
                rect(2, 150.0, 5.0, 30.0, 30.0),
                rect(3, 150.0, 5.0, 30.0, 30.0),
            ],
        );
        assert_eq!(map.param_at(160, 20), Some(3));
        assert_eq!(map.param_at(20, 20), Some(1));
    }

    #[test]
    fn host_pixels_are_divided_by_the_scale() {
        let map = ControlMap::default();
        map.set(2.0, vec![rect(4, 10.0, 10.0, 10.0, 10.0)]);
        assert_eq!(map.param_at(30, 30), Some(4));
        assert_eq!(map.param_at(15, 15), None);
    }

    #[test]
    fn unusable_boxes_and_scales_are_ignored_and_clear_empties_the_map() {
        let map = ControlMap::default();
        map.set(
            f64::NAN,
            vec![
                rect(1, f64::NAN, 0.0, 10.0, 10.0),
                rect(2, 0.0, 0.0, 0.0, 10.0),
                rect(3, 0.0, 0.0, 10.0, 10.0),
            ],
        );
        assert_eq!(map.param_at(5, 5), Some(3));
        map.clear();
        assert_eq!(map.param_at(5, 5), None);
    }
}
