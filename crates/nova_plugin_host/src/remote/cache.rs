//! What the host asks of a remote plugin's parameters again and again (their list, and
//! the text for a value, which a DAW asks each time it shows a value, and the tail), kept on the host's
//! side so each answer crosses to the helper once: a helper busy on its main thread then
//! holds the host's only for what it hasn't been asked before. Both go when the plugin
//! says its parameters changed, and with a new helper.

use std::collections::HashMap;

use crate::{HostRequest, ParamInfo, Tail};

/// The most value texts kept; past it they are dropped and asked again.
const TEXTS: usize = 1024;
/// The longest text kept (a value's text is a few characters; a longer one is asked for
/// each time rather than held).
const TEXT_BYTES: usize = 256;

#[derive(Debug, Default)]
pub(super) struct ParamCache {
    params: Option<Vec<ParamInfo>>,
    /// Each parameter's text for a value, by the value's bits.
    texts: HashMap<(u32, u64), Option<String>>,
    /// The tail at a rate (its bits), and whether it is an estimate. It may follow any
    /// value (a reverb's decay), so it goes with the texts.
    tail: Option<(u64, Option<Tail>, bool)>,
}

impl ParamCache {
    pub(super) fn params(&self) -> Option<Vec<ParamInfo>> {
        self.params.clone()
    }

    pub(super) fn keep_params(&mut self, params: &[ParamInfo]) {
        self.params = Some(params.to_vec());
    }

    pub(super) fn text(&self, id: u32, value: f64) -> Option<Option<String>> {
        self.texts.get(&(id, value.to_bits())).cloned()
    }

    pub(super) fn keep_text(&mut self, id: u32, value: f64, text: Option<String>) {
        if text.as_ref().is_some_and(|text| text.len() > TEXT_BYTES) {
            return;
        }
        if self.texts.len() >= TEXTS {
            self.texts.clear();
        }
        self.texts.insert((id, value.to_bits()), text);
    }

    pub(super) fn tail(&self, sample_rate: f64) -> Option<(Option<Tail>, bool)> {
        self.tail
            .filter(|(rate, ..)| *rate == sample_rate.to_bits())
            .map(|(_, tail, estimate)| (tail, estimate))
    }

    pub(super) fn keep_tail(&mut self, sample_rate: f64, tail: Option<Tail>, estimate: bool) {
        self.tail = Some((sample_rate.to_bits(), tail, estimate));
    }

    /// Forgets what the plugin's requests make stale: everything once its parameters
    /// changed, and the texts once any value or its state did (a value's text may follow
    /// another parameter: a delay's time, by its sync switch).
    pub(super) fn heard(&mut self, requests: &[HostRequest]) {
        if requests
            .iter()
            .any(|request| matches!(request, HostRequest::ParamsRescan(_)))
        {
            self.clear();
        } else if requests.iter().any(|request| {
            matches!(
                request,
                HostRequest::ParamChanged { .. }
                    | HostRequest::StateDirty
                    | HostRequest::TailChanged
            )
        }) {
            self.forget_texts();
        }
    }

    /// Forgets the texts (a value changed, or the plugin was activated at another rate).
    pub(super) fn forget_texts(&mut self) {
        self.texts.clear();
        self.tail = None;
    }

    pub(super) fn clear(&mut self) {
        self.params = None;
        self.forget_texts();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_are_kept_by_value_and_a_rescan_forgets_everything() {
        let mut cache = ParamCache::default();
        cache.keep_text(1, 0.5, Some("50 %".into()));
        cache.keep_text(1, 0.25, None);
        assert_eq!(cache.text(1, 0.5), Some(Some("50 %".into())));
        assert_eq!(cache.text(1, 0.25), Some(None), "no text is an answer too");
        assert_eq!(cache.text(2, 0.5), None);
        cache.keep_text(3, 0.5, Some("x".repeat(TEXT_BYTES + 1)));
        assert_eq!(cache.text(3, 0.5), None, "too long to keep");
        cache.keep_params(&[]);
        assert_eq!(cache.params(), Some(Vec::new()));
        cache.heard(&[HostRequest::ParamChanged { id: 1, value: 0.1 }]);
        assert!(cache.params().is_some());
        assert_eq!(cache.text(1, 0.5), None, "a value changed: the texts go");
        cache.keep_text(1, 0.5, Some("50 %".into()));
        cache.heard(&[HostRequest::ParamsRescan(1)]);
        assert_eq!((cache.params(), cache.text(1, 0.5)), (None, None));
    }

    #[test]
    fn the_tail_is_kept_per_rate_and_forgotten_with_the_texts() {
        let mut cache = ParamCache::default();
        cache.keep_tail(48_000.0, Some(Tail::Samples(96_000)), true);
        assert_eq!(
            cache.tail(48_000.0),
            Some((Some(Tail::Samples(96_000)), true))
        );
        assert_eq!(cache.tail(44_100.0), None, "asked again at another rate");
        cache.heard(&[HostRequest::TailChanged]);
        assert_eq!(cache.tail(48_000.0), None);
        cache.keep_tail(48_000.0, None, false);
        cache.heard(&[HostRequest::ParamChanged { id: 1, value: 0.1 }]);
        assert_eq!(cache.tail(48_000.0), None, "a value may change it");
    }
}
