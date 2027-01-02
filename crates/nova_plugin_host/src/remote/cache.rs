//! What the host asks of a remote plugin's parameters again and again (their list, their
//! values, the text for a value, which a DAW asks each time it shows a value, and the
//! tail), kept on the host's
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
/// The most parameter values kept; past it one is asked each time.
const VALUES: usize = 8192;

#[derive(Debug, Default)]
pub(super) struct ParamCache {
    params: Option<Vec<ParamInfo>>,
    /// Each parameter's text for a value, by the value's bits.
    texts: HashMap<(u32, u64), Option<String>>,
    /// The tail at a rate (its bits), and whether it is an estimate. It may follow any
    /// value (a reverb's decay), so it goes with the texts.
    tail: Option<(u64, Option<Tail>, bool)>,
    /// Each parameter's value as last heard (`None`: the plugin has no such parameter).
    values: HashMap<u32, Option<f64>>,
    /// Values to ask again at the next poll: every one after automation, one the host set
    /// (the plugin may round it).
    stale: Vec<u32>,
    all_stale: bool,
    /// Values the host set since the poll asking for values went: its answer is older.
    set_since_asked: Vec<u32>,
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

    pub(super) fn value(&self, id: u32) -> Option<Option<f64>> {
        self.values.get(&id).copied()
    }

    /// Keeps a value the helper answered.
    pub(super) fn keep_value(&mut self, id: u32, value: Option<f64>) {
        if self.values.len() < VALUES || self.values.contains_key(&id) {
            self.values.insert(id, value);
        }
    }

    /// Keeps a value the host set, and asks for the plugin's at the next poll.
    pub(super) fn set_value(&mut self, id: u32, value: f64) {
        if let Some(kept) = self.values.get_mut(&id) {
            *kept = Some(value);
            self.stale.push(id);
            self.set_since_asked.push(id);
        }
    }

    /// Every value kept may have changed (automation played).
    pub(super) fn values_stale(&mut self) {
        self.all_stale = true;
    }

    /// The values to ask again with the next poll.
    pub(super) fn take_stale_values(&mut self) -> Vec<u32> {
        self.set_since_asked.clear();
        let mut ids = if std::mem::take(&mut self.all_stale) {
            self.stale.clear();
            self.values.keys().copied().collect()
        } else {
            std::mem::take(&mut self.stale)
        };
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Takes the values a poll answered, but for ones the host set since (they are asked
    /// again).
    pub(super) fn refreshed(&mut self, values: &[(u32, Option<f64>)]) {
        for (id, value) in values {
            if self.values.contains_key(id) && !self.set_since_asked.contains(id) {
                self.values.insert(*id, *value);
            }
        }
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
        for request in requests {
            match request {
                HostRequest::ParamChanged { id, value } if self.values.contains_key(id) => {
                    self.values.insert(*id, Some(*value));
                }
                // The plugin changed its state or loaded a preset itself: any value may
                // have gone with it.
                HostRequest::StateDirty | HostRequest::PresetLoaded { .. } => {
                    self.all_stale = true;
                }
                _ => {}
            }
        }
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

    /// Forgets everything: the plugin's parameters, values or state may all be new.
    pub(super) fn clear(&mut self) {
        self.params = None;
        self.values.clear();
        self.stale.clear();
        self.all_stale = false;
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
    fn values_are_kept_refreshed_by_polls_and_not_overwritten_by_older_answers() {
        let mut cache = ParamCache::default();
        assert_eq!(cache.value(1), None, "asked the first time");
        cache.keep_value(1, Some(0.5));
        cache.keep_value(2, None);
        assert_eq!(
            (cache.value(1), cache.value(2)),
            (Some(Some(0.5)), Some(None))
        );
        assert!(cache.take_stale_values().is_empty(), "nothing to refresh");
        // The plugin's editor moved it: heard at once.
        cache.heard(&[HostRequest::ParamChanged { id: 1, value: 0.25 }]);
        assert_eq!(cache.value(1), Some(Some(0.25)));
        // The host set it: kept, and the plugin's own value asked for.
        cache.set_value(1, 0.7);
        assert_eq!(cache.value(1), Some(Some(0.7)));
        assert_eq!(cache.take_stale_values(), [1]);
        // Set again while that poll is out: its older answer doesn't undo it.
        cache.set_value(1, 0.9);
        cache.refreshed(&[(1, Some(0.7))]);
        assert_eq!(cache.value(1), Some(Some(0.9)));
        assert_eq!(cache.take_stale_values(), [1]);
        cache.refreshed(&[(1, Some(0.875))]);
        assert_eq!(cache.value(1), Some(Some(0.875)), "the plugin rounded it");
        // Automation played, or the plugin changed its state: every value is asked again.
        cache.values_stale();
        assert_eq!(cache.take_stale_values(), [1, 2]);
        cache.heard(&[HostRequest::StateDirty]);
        assert_eq!(cache.take_stale_values(), [1, 2]);
        cache.heard(&[HostRequest::ParamsRescan(1)]);
        assert_eq!(cache.value(1), None, "a rescan forgets them");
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
