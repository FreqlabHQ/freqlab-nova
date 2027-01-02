//! A modulation matrix: sources routed to destinations with an amount per route.

/// One route of a [`ModMatrix`]: `source` into `destination` by `amount`, optionally scaled by
/// a second source (`via`: "LFO 1 to cutoff, by the mod wheel").
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Route {
    /// The source's index.
    pub source: usize,
    /// The destination's index.
    pub destination: usize,
    /// How much of the source reaches it (negative inverts).
    pub amount: f32,
    /// A source scaling the route, if any.
    pub via: Option<usize>,
}

/// The modulation section of a synth or effect: `S` sources (LFOs, envelopes, velocity,
/// key tracking, macros), `D` destinations (cutoff, pitch, pan, a slot's control) and up to
/// `R` routes between them. Set the sources' values, [`compute`](Self::compute), and read each
/// destination's summed modulation, which the plugin adds to that control's own value. Fixed
/// size; allocates nothing.
#[derive(Debug, Clone)]
pub struct ModMatrix<const S: usize, const D: usize, const R: usize> {
    sources: [f32; S],
    routes: [Option<Route>; R],
    outputs: [f32; D],
}

impl<const S: usize, const D: usize, const R: usize> Default for ModMatrix<S, D, R> {
    fn default() -> Self {
        Self {
            sources: [0.0; S],
            routes: [None; R],
            outputs: [0.0; D],
        }
    }
}

impl<const S: usize, const D: usize, const R: usize> ModMatrix<S, D, R> {
    /// No routes, every source at 0.
    pub fn new() -> Self {
        Self::default()
    }

    /// Source `index`'s value now (an LFO's output, an envelope's level, velocity 0..1);
    /// ignored past the last source or when not finite.
    pub fn set_source(&mut self, index: usize, value: f32) {
        if let Some(source) = self.sources.get_mut(index)
            && value.is_finite()
        {
            *source = value;
        }
    }

    /// Puts `route` in slot `slot` (`None` clears it). False, and nothing changes, when the
    /// slot or one of its indices is out of range.
    pub fn set_route(&mut self, slot: usize, route: Option<Route>) -> bool {
        let fits = route.is_none_or(|route| {
            route.source < S
                && route.destination < D
                && route.via.is_none_or(|via| via < S)
                && route.amount.is_finite()
        });
        match self.routes.get_mut(slot) {
            Some(place) if fits => {
                *place = route;
                true
            }
            _ => false,
        }
    }

    /// The route in slot `slot`.
    pub fn route(&self, slot: usize) -> Option<Route> {
        self.routes.get(slot).copied().flatten()
    }

    /// Sums every route into its destination, from the sources as they are now.
    pub fn compute(&mut self) {
        self.outputs = [0.0; D];
        for route in self.routes.iter().flatten() {
            let scale = route.via.map_or(1.0, |via| self.sources[via]);
            self.outputs[route.destination] += self.sources[route.source] * route.amount * scale;
        }
    }

    /// Destination `index`'s summed modulation, as the last [`compute`](Self::compute) left
    /// it; 0 past the last destination.
    pub fn output(&self, index: usize) -> f32 {
        self.outputs.get(index).copied().unwrap_or(0.0)
    }

    /// Every destination's summed modulation.
    pub fn outputs(&self) -> &[f32; D] {
        &self.outputs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LFO: usize = 0;
    const ENVELOPE: usize = 1;
    const WHEEL: usize = 2;
    const CUTOFF: usize = 0;
    const PITCH: usize = 1;

    #[test]
    fn routes_add_into_their_destinations_scaled_by_their_via() {
        let mut matrix = ModMatrix::<3, 2, 4>::new();
        assert!(matrix.set_route(
            0,
            Some(Route {
                source: LFO,
                destination: CUTOFF,
                amount: 0.5,
                via: Some(WHEEL)
            })
        ));
        assert!(matrix.set_route(
            1,
            Some(Route {
                source: ENVELOPE,
                destination: CUTOFF,
                amount: 1.0,
                via: None
            })
        ));
        assert!(matrix.set_route(
            2,
            Some(Route {
                source: LFO,
                destination: PITCH,
                amount: -2.0,
                via: None
            })
        ));
        matrix.set_source(LFO, 1.0);
        matrix.set_source(ENVELOPE, 0.25);
        matrix.set_source(WHEEL, 0.5);
        matrix.compute();
        assert_eq!(matrix.output(CUTOFF), 1.0 * 0.5 * 0.5 + 0.25);
        assert_eq!(matrix.output(PITCH), -2.0);
        assert_eq!(matrix.output(9), 0.0);
    }

    #[test]
    fn routes_out_of_range_are_refused_and_cleared_ones_drop_out() {
        let mut matrix = ModMatrix::<2, 2, 2>::new();
        let route = Route {
            source: 0,
            destination: 1,
            amount: 1.0,
            via: None,
        };
        assert!(!matrix.set_route(2, Some(route)), "no such slot");
        assert!(!matrix.set_route(
            0,
            Some(Route {
                destination: 5,
                ..route
            })
        ));
        assert!(!matrix.set_route(
            0,
            Some(Route {
                via: Some(7),
                ..route
            })
        ));
        assert!(!matrix.set_route(
            0,
            Some(Route {
                amount: f32::NAN,
                ..route
            })
        ));
        assert!(matrix.set_route(0, Some(route)));
        matrix.set_source(0, 0.75);
        matrix.compute();
        assert_eq!(matrix.output(1), 0.75);
        assert!(matrix.set_route(0, None));
        matrix.compute();
        assert_eq!(matrix.outputs(), &[0.0, 0.0]);
    }
}
