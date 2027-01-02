//! What hosts draw from the unit beside its parameters: the overview a host shows of it
//! (`ParametersForOverview`) and its frequency response (`FrequencyResponse`), from the
//! plugin's EQ response curve.

use std::mem::size_of;

use super::PropertyOut;
use crate::instance::Instance;
use crate::sys::*;

/// `PluginParamsQuery::response_curve`'s EQ kind: dB over Hz.
const EQ_CURVE: u32 = 0;

/// Linear magnitudes for the EQ curve's dB at each frequency in `bins` up to the first
/// negative one (the host's end mark), or `None` when the plugin draws no EQ curve.
fn magnitudes(
    bins: &mut [AudioUnitFrequencyResponseBin],
    curve: impl FnOnce(&[f32], &mut [f32]) -> bool,
) -> Option<()> {
    let used = bins
        .iter()
        .position(|bin| bin.mFrequency < 0.0)
        .unwrap_or(bins.len());
    let frequencies: Vec<f32> = bins[..used]
        .iter()
        .map(|bin| bin.mFrequency as f32)
        .collect();
    let mut decibels = vec![0.0; used];
    if !curve(&frequencies, &mut decibels) {
        return None;
    }
    for (bin, db) in bins.iter_mut().zip(decibels) {
        bin.mMagnitude = 10f64.powf(f64::from(db) / 20.0);
    }
    Some(())
}

impl Instance {
    /// Whether the plugin draws an EQ curve: one frequency in range says.
    fn has_frequency_response(&self) -> bool {
        self.engine
            .caps
            .params
            .response_curve(EQ_CURVE, &[1000.0], &mut [0.0])
    }

    /// `GetPropertyInfo` for `FrequencyResponse`: any element of any scope, as the
    /// response is the unit's.
    pub(super) fn frequency_response_info(
        &self,
        scope: u32,
        element: u32,
    ) -> Result<(u32, bool), OSStatus> {
        self.check_element(scope, element)?;
        if !self.has_frequency_response() {
            return Err(kAudioUnitErr_InvalidProperty);
        }
        let size =
            kNumberOfResponseFrequencies as usize * size_of::<AudioUnitFrequencyResponseBin>();
        Ok((size as u32, false))
    }

    /// `FrequencyResponse`: the host's bins with their magnitudes filled in (linear, 1
    /// for 0 dB). `[main-thread]`
    pub(super) fn frequency_response(&self, out: &mut PropertyOut) -> Result<u32, OSStatus> {
        let mut bins: Vec<AudioUnitFrequencyResponseBin> = out.request_items();
        magnitudes(&mut bins, |x, y| {
            self.engine.caps.params.response_curve(EQ_CURVE, x, y)
        })
        .ok_or(kAudioUnitErr_InvalidProperty)?;
        out.put_items(&bins)
    }

    /// `GetPropertyInfo` for `ParametersForOverview`: every parameter the overview would
    /// take; the size of the host's buffer says how many it wants.
    pub(super) fn overview_info(&self) -> Result<(u32, bool), OSStatus> {
        let count = self.engine.overview_params(usize::MAX).len();
        if count == 0 {
            return Err(kAudioUnitErr_InvalidProperty);
        }
        Ok(((count * size_of::<AudioUnitParameter>()) as u32, false))
    }

    /// `ParametersForOverview`: as many of the overview's parameters as the host's
    /// buffer holds, most important first. `[main-thread]`
    pub(super) fn overview(&self, out: &mut PropertyOut) -> Result<u32, OSStatus> {
        let params: Vec<AudioUnitParameter> = self
            .engine
            .overview_params(usize::MAX)
            .into_iter()
            .map(|id| AudioUnitParameter {
                mAudioUnit: self.unit(),
                mParameterID: id,
                mScope: kAudioUnitScope_Global,
                mElement: 0,
            })
            .collect();
        out.put_items(&params)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bins(frequencies: &[f64]) -> Vec<AudioUnitFrequencyResponseBin> {
        frequencies
            .iter()
            .map(|&frequency| AudioUnitFrequencyResponseBin {
                mFrequency: frequency,
                mMagnitude: -7.0,
            })
            .collect()
    }

    #[test]
    fn decibels_become_linear_magnitudes_up_to_the_hosts_end_mark() {
        let mut response = bins(&[100.0, 1000.0, -1.0, 5000.0]);
        let mut asked = Vec::new();
        let answered = magnitudes(&mut response, |x, y| {
            asked.extend_from_slice(x);
            y.copy_from_slice(&[0.0, 20.0]);
            true
        });
        assert_eq!(answered, Some(()));
        assert_eq!(asked, [100.0, 1000.0]);
        assert_eq!(response[0].mMagnitude, 1.0);
        assert!((response[1].mMagnitude - 10.0).abs() < 1e-9);
        assert_eq!(response[2].mMagnitude, -7.0, "past the mark, untouched");
        assert_eq!(response[3].mMagnitude, -7.0);
    }

    #[test]
    fn a_plugin_without_an_eq_curve_answers_nothing() {
        let mut response = bins(&[100.0]);
        assert_eq!(magnitudes(&mut response, |_, _| false), None);
    }
}
