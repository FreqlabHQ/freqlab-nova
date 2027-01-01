//! Hooks a product adds around a hosted plugin without changing the kit: a gate that may
//! refuse a load (a licence or trial check), a policy node on the output (a trial
//! limiter), and a hosting policy that decides where plugins run and their editors show
//! (a product that always sandboxes, or trusts a list of plugins in process). By default
//! there is none of them.

use nova_graph::{Node, NodeLayout, ProcessContext};
use nova_plugin_host::PluginDescription;

use crate::plugin::{EditorWindow, Isolation};

/// A load about to happen.
#[derive(Debug, Clone, Copy)]
pub struct GateRequest<'a> {
    /// The plugin to be loaded.
    pub description: &'a PluginDescription,
    /// The version its source gives (a build number, a release version).
    pub version: &'a str,
    /// The source's name ([`crate::source::PluginSource::name`]).
    pub source: &'a str,
}

/// What a [`LoadGate`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    /// Go ahead with the load.
    Allow,
    /// Refused, with what to tell the user.
    Refuse(String),
}

/// Checked on the main thread before every load, reload and swap. Keep it quick: the
/// load waits for it.
pub trait LoadGate: Send + Sync {
    /// Decides whether `request` may load.
    fn check(&self, request: &GateRequest<'_>) -> GateDecision;
}

impl<F: Fn(&GateRequest<'_>) -> GateDecision + Send + Sync> LoadGate for F {
    fn check(&self, request: &GateRequest<'_>) -> GateDecision {
        self(request)
    }
}

/// Where a product's rack runs each plugin and shows its editor, and what its user may
/// change. Without one the user chooses both in the rack's settings, starting from
/// [`RackSpec::isolation`](crate::rack::RackSpec) (and a project never puts a plugin in
/// process that the user didn't allow there on this machine).
///
/// Asked on the main thread before every load: keep it quick.
pub trait HostingPolicy: Send + Sync {
    /// Where `plugin` runs: `Some` decides it, and the rack doesn't offer the choice while
    /// it is hosted; `None` leaves it to the user.
    fn isolation(&self, plugin: &PluginDescription) -> Option<Isolation> {
        let _ = plugin;
        None
    }

    /// Where an editor that can't be embedded shows: `Some` decides it for good; `None`
    /// leaves it to the user.
    fn editor_window(&self) -> Option<EditorWindow> {
        None
    }
}

/// Decides where each plugin runs from its description (an allow-list, a store's verdict):
/// `Some` decides, `None` leaves it to the user.
impl<F: Fn(&PluginDescription) -> Option<Isolation> + Send + Sync> HostingPolicy for F {
    fn isolation(&self, plugin: &PluginDescription) -> Option<Isolation> {
        self(plugin)
    }
}

/// A ready-made hosting policy: the same answers for every plugin (`None` leaves that one
/// to the user).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FixedHosting {
    /// Where every plugin runs.
    pub isolation: Option<Isolation>,
    /// Where an editor that can't be embedded shows.
    pub editor_window: Option<EditorWindow>,
}

impl HostingPolicy for FixedHosting {
    fn isolation(&self, _plugin: &PluginDescription) -> Option<Isolation> {
        self.isolation
    }

    fn editor_window(&self) -> Option<EditorWindow> {
        self.editor_window
    }
}

/// Makes the node that sits between the hosted plugin and the rack's output (after the
/// channel mapping), for as long as `description` is hosted. The node runs on the audio
/// thread under the graph's rules: no allocation, locks or blocking.
pub trait OutputPolicy: Send + Sync {
    /// `None`: nothing for this plugin.
    fn node(&self, channels: u32, description: &PluginDescription) -> Option<Box<dyn Node>>;
}

/// A ready-made policy node: silence of `gap` frames every `period` frames, faded in and
/// out over `fade` frames (a trial version's audible limit).
#[derive(Debug)]
pub struct PeriodicSilence {
    channels: u32,
    period: u64,
    gap: u64,
    fade: u64,
    position: u64,
}

impl PeriodicSilence {
    /// A node passing `channels` channels, silent for the last `gap` frames of every `period`
    /// frames. `period` is at least 1, `gap` at most `period`, and `fade` at most half of `gap`.
    pub fn new(channels: u32, period: u64, gap: u64, fade: u64) -> Self {
        let period = period.max(1);
        let gap = gap.min(period);
        Self {
            channels,
            period,
            gap,
            fade: fade.min(gap / 2),
            position: 0,
        }
    }

    fn gain(&self, position: u64) -> f32 {
        let phase = position % self.period;
        let start = self.period - self.gap;
        if phase < start {
            return 1.0;
        }
        let into = phase - start;
        let left = self.period - phase;
        let edge = into.min(left);
        if self.fade > 0 && edge < self.fade {
            1.0 - edge as f32 / self.fade as f32
        } else {
            0.0
        }
    }
}

impl Node for PeriodicSilence {
    fn layout(&self) -> NodeLayout {
        NodeLayout::audio(self.channels, self.channels)
    }

    fn name(&self) -> &str {
        "periodic silence"
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        let frames = context.frames();
        for channel in 0..self.channels as usize {
            let start = self.position;
            let (input, output) = context.io(channel, channel);
            for (n, (y, x)) in output.iter_mut().zip(input).enumerate() {
                *y = x * self.gain(start + n as u64);
            }
        }
        self.position += frames as u64;
    }

    fn reset(&mut self) {
        self.position = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_graph::EventBuffer;

    #[test]
    fn periodic_silence_mutes_its_gap_with_fades() {
        let mut node = PeriodicSilence::new(1, 100, 40, 10);
        let input = vec![vec![1.0; 200]];
        let mut output = vec![vec![0.0; 200]];
        let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
        let mut context =
            ProcessContext::new(200, &input, &mut output, &events_in, &mut events_out, None);
        nova_alloc_check::assert_no_alloc(|| node.process(&mut context));
        let out = &output[0];
        assert_eq!(out[0], 1.0);
        assert_eq!(out[59], 1.0);
        assert!(out[65] > 0.0 && out[65] < 1.0, "fading out");
        assert_eq!(out[80], 0.0);
        assert!(out[95] > 0.0 && out[95] < 1.0, "fading back in");
        assert_eq!(out[100], 1.0);
        assert_eq!(out[180], 0.0, "and again next period");
    }

    #[test]
    fn a_closure_is_a_gate() {
        let gate = |request: &GateRequest<'_>| {
            if request.source == "Store" {
                GateDecision::Refuse("not licensed".into())
            } else {
                GateDecision::Allow
            }
        };
        let description = PluginDescription {
            format: nova_plugin_host::PluginFormat::Clap,
            id: "x".into(),
            name: "X".into(),
            vendor: String::new(),
            version: String::new(),
            description: String::new(),
            url: String::new(),
            manual_url: String::new(),
            support_url: String::new(),
            features: Vec::new(),
            path: "/x.clap".into(),
            index: 0,
            clap_version: String::new(),
            modified: None,
            ports: None,
        };
        let request = |source| GateRequest {
            description: &description,
            version: "1",
            source,
        };
        let gate: &dyn LoadGate = &gate;
        assert_eq!(gate.check(&request("Installed")), GateDecision::Allow);
        assert!(matches!(
            gate.check(&request("Store")),
            GateDecision::Refuse(_)
        ));
    }
}
