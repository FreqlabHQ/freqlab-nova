//! The plugin's state as the parameter name and text hooks see it.

use nova_params::ParamStore;

use crate::data::DataMap;

/// The plugin's current state, for [`Dsp::param_name`](crate::Dsp::param_name) and
/// [`Dsp::param_text`](crate::Dsp::param_text): every parameter's value and the plugin
/// data. A control whose meaning follows another parameter or the plugin data (a slot's
/// control, named and shown for the effect in that slot) reads it from here.
#[derive(Clone, Copy)]
pub struct ParamState<'a> {
    params: &'a ParamStore,
    data: &'a DataMap,
}

impl<'a> ParamState<'a> {
    // The web build answers hosts nothing: only the native plugin makes one.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn new(params: &'a ParamStore, data: &'a DataMap) -> Self {
        Self { params, data }
    }

    /// Parameter `index`'s (`param_index::*`) current plain value; 0 for an index past
    /// the last parameter.
    pub fn param(&self, index: usize) -> f64 {
        if index < self.params.specs().len() {
            self.params.get_at(index)
        } else {
            0.0
        }
    }

    /// The plugin data, as the editor last set it or a state load restored it.
    pub fn data(&self) -> &'a DataMap {
        self.data
    }
}

impl std::fmt::Debug for ParamState<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParamState")
            .field("params", &self.params.specs().len())
            .field("data", &self.data.len())
            .finish()
    }
}
