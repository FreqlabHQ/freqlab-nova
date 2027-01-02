//! Wiring a plugin again after it changed its buses or note ports, without reloading it:
//! its chain comes down, and once its node has left the audio thread (so the plugin is
//! inactive, as a change of ports needs) the slot asks it for the slot's layouts again
//! and builds the chain for what it has now. The user's routing carries over where the
//! new buses still have its channels.

use super::{FailedChain, Level, Slot};

impl Slot {
    /// Takes the chain down to wire the plugin again (at once when inactive, else once its
    /// node has left the audio thread: see [`finish_rewire`](Self::finish_rewire)).
    pub(super) fn rewire(&mut self) {
        let Some(mut active) = self.active.take() else {
            // The next activation builds the chain for its ports.
            self.refit_ports();
            return;
        };
        if let Some(chain) = active.chain.take() {
            // The rebuilt chain is bypassed at once if the slot is.
            self.bypass_ring = None;
            self.rewiring = Some(chain.plugin());
            active.remove_nodes(chain.nodes);
            if self.may_pass_through() && self.placeholder.is_none() {
                active.pass_through(&self.config.inputs, &self.config.outputs);
            }
            active.graph.commit();
        }
        self.active = Some(active);
        if self.rewiring.is_none() {
            self.refit_ports();
        }
    }

    /// Whether the chain is down, waiting to be wired again.
    pub fn is_rewiring(&self) -> bool {
        self.rewiring.is_some()
    }

    /// Builds the chain again once the old node has left the audio thread.
    pub(super) fn finish_rewire(&mut self) {
        let Some(node) = self.rewiring else {
            return;
        };
        let Some(mut active) = self.active.take() else {
            self.rewiring = None;
            return;
        };
        if active.graph.is_leaving(node) {
            self.active = Some(active);
            return;
        }
        self.rewiring = None;
        self.refit_ports();
        if let Some(mut current) = self.current.take() {
            match self.swap_in(&mut active, &mut current) {
                Ok(()) => self.log.push(
                    Level::Info,
                    format!("{} changed its ports: rewired", current.plugin.name()),
                ),
                // Silent until the next load or activation, as a chain activation couldn't
                // wire is.
                Err(FailedChain { error, .. }) => {
                    self.log.push(
                        Level::Error,
                        format!("couldn't wire {} again: {error}", current.plugin.name()),
                    );
                }
            }
            self.current = Some(current);
        }
        self.active = Some(active);
        self.push_matrices();
    }

    /// Asks the (inactive) plugin for the slot's layouts again and fits the routing to the
    /// buses it has now.
    fn refit_ports(&mut self) {
        let Some(mut current) = self.current.take() else {
            return;
        };
        let old = (current.inputs.clone(), current.outputs.clone());
        self.configure_plugin(&mut current);
        let rack = (self.config.inputs.clone(), self.config.outputs.clone());
        self.fit_matrices(Some((rack, old)), (&current.inputs, &current.outputs));
        self.current = Some(current);
    }
}
