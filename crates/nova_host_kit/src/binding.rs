//! What a slot follows: one identity from one source, and what the source's events mean
//! for it.
//!
//! A slot binds to an *identity* from one source: the plugin's identifier, or a project
//! the source names (a companion app's project, whose plugin may change ID between
//! builds). It follows that identity's builds on its own, but it asks before following
//! its source to another identity, unless the user turned on auto-follow.
//!
//! Identities are only unique within a source (two sources hosting the same plugin by its
//! identifier name the same identity), so a slot acts only on events from the source it is
//! bound to. A host that starts watching the bundle a slot already plays moves the binding
//! to the watcher with [`Binding::rebind`].
//!
//! When the source stops offering the identity (its preview closed, the source
//! disconnected, it moved to another project), the slot goes to standby: an effect passes
//! its input through dry and an instrument is silent, and the user may follow the source
//! or stay with the last build.
//!
//! [`Binding`] is the decision half, without plugins or threads: it takes
//! [`SourceEvent`]s and returns the [`Follow`] to load, and the host does the loading.

use serde::{Deserialize, Serialize};

use crate::rematch::MappingHint;
use crate::source::SourceEvent;

/// The source and identity a slot is bound to (saved with the session).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bound {
    /// The source's name ([`crate::source::PluginSource::name`]).
    pub source: String,
    /// The identity followed: a plugin's identifier, or a project the source names.
    pub identity: String,
}

/// Why a slot is in standby.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum StandbyReason {
    /// The source closed the identity's preview or can't offer it now.
    Unavailable {
        /// The source's reason, for the user.
        reason: String,
    },
    /// The source lost its link.
    Disconnected {
        /// The source's reason, for the user.
        reason: String,
    },
    /// The source works on another identity now ([`Binding::offer`] says which).
    MovedOn,
}

/// Another identity the source offers, for the user to follow or not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    /// The offering source's name.
    pub source: String,
    /// The identity offered.
    pub identity: String,
    /// The plugin to load for it.
    pub identifier: String,
    /// Its build's version.
    pub version: String,
}

/// A load the binding asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct Follow {
    /// The source's name.
    pub source: String,
    /// The identity to bind to.
    pub identity: String,
    /// The plugin to load for it ([`crate::catalog::CatalogEntry::identifier`]).
    pub identifier: String,
    /// The build's version, to show and record.
    pub version: String,
    /// Parameters the source renamed or renumbered, if it knows.
    pub hint: Option<MappingHint>,
    /// A new build of the bound identity: its state, mapping and routing carry over. False
    /// for another identity, which starts from its own remembered mapping or afresh.
    pub same_identity: bool,
}

/// What the binding decided about one event.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Decision {
    /// Nothing for this slot.
    Ignore,
    /// Load this build or identity.
    Load(Follow),
    /// The slot went to standby, left it, or its reason changed.
    StandbyChanged,
    /// A build failed: the current one keeps running; tell the user.
    Failed(String),
    /// The source offers another identity; the slot keeps playing what it has.
    Offered,
}

/// What a slot is doing, for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SlotState {
    /// Nothing hosted.
    Empty,
    /// Playing the hosted plugin.
    Live,
    /// A new build is coming in: the crossfade and the parameter re-matching.
    Reloading,
    /// The source isn't offering the plugin: dry (effect) or silent (instrument), until
    /// the user follows or stays, or the source comes back.
    Standby,
    /// The plugin can't be loaded here; its state is kept.
    Placeholder,
}

impl SlotState {
    /// The state from the slot's flags; standby wins over reloading.
    pub fn of(hosting: bool, placeholder: bool, standby: bool, reloading: bool) -> Self {
        match (hosting, placeholder) {
            (false, true) => Self::Placeholder,
            (false, false) => Self::Empty,
            _ if standby => Self::Standby,
            _ if reloading => Self::Reloading,
            _ => Self::Live,
        }
    }
}

/// The binding of one slot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Binding {
    bound: Option<Bound>,
    /// The identifier hosted for the bound identity.
    identifier: Option<String>,
    standby: Option<StandbyReason>,
    offer: Option<Offer>,
    /// Follow the source to another identity without asking.
    pub auto_follow: bool,
    /// Never follow the source to another identity (its builds are still followed).
    pub pinned: bool,
}

impl Binding {
    /// The source and identity bound to, if any.
    pub fn bound(&self) -> Option<&Bound> {
        self.bound.as_ref()
    }

    /// Why the slot is in standby, if it is.
    pub fn standby(&self) -> Option<&StandbyReason> {
        self.standby.as_ref()
    }

    /// The other identity the source offers, while the user hasn't decided.
    pub fn offer(&self) -> Option<&Offer> {
        self.offer.as_ref()
    }

    /// Restores a session's binding; the slot isn't in standby until a source says so.
    pub fn restore(&mut self, bound: Option<Bound>, identifier: Option<String>) {
        self.bound = bound;
        self.identifier = identifier;
        self.standby = None;
        self.offer = None;
    }

    /// A load finished: the slot is bound to what it now hosts and plays it.
    pub fn loaded(&mut self, source: &str, identity: &str, identifier: &str) {
        self.bound = Some(Bound {
            source: source.to_owned(),
            identity: identity.to_owned(),
        });
        self.identifier = Some(identifier.to_owned());
        self.standby = None;
        if self.is_offered(source, identity) {
            self.offer = None;
        }
    }

    /// The bound identity now comes from `source` (the host began watching the bundle the
    /// slot plays). Does nothing for an unbound slot.
    pub fn rebind(&mut self, source: &str) {
        if let Some(bound) = &mut self.bound
            && bound.source != source
        {
            source.clone_into(&mut bound.source);
        }
    }

    /// The slot was emptied; auto-follow and pinning stay.
    pub fn unbound(&mut self) {
        *self = Self {
            auto_follow: self.auto_follow,
            pinned: self.pinned,
            ..Self::default()
        };
    }

    fn is_bound(&self, source: &str, identity: &str) -> bool {
        self.bound
            .as_ref()
            .is_some_and(|b| b.source == source && b.identity == identity)
    }

    fn is_offered(&self, source: &str, identity: &str) -> bool {
        self.offer
            .as_ref()
            .is_some_and(|o| o.source == source && o.identity == identity)
    }

    /// What `event` from the source named `source` means for the slot.
    pub fn on_event(&mut self, source: &str, event: &SourceEvent) -> Decision {
        match event {
            SourceEvent::ListChanged => Decision::Ignore,
            SourceEvent::BuildReady {
                identity,
                identifier,
                version,
                hint,
            } => {
                if self.is_bound(source, identity) {
                    Decision::Load(Follow {
                        source: source.to_owned(),
                        identity: identity.clone(),
                        identifier: identifier.clone(),
                        version: version.clone(),
                        hint: hint.clone(),
                        same_identity: true,
                    })
                } else {
                    // A newer build of what's on offer: Follow loads that one.
                    if self.is_offered(source, identity)
                        && let Some(offer) = &mut self.offer
                    {
                        offer.identifier.clone_from(identifier);
                        offer.version.clone_from(version);
                    }
                    Decision::Ignore
                }
            }
            SourceEvent::BuildFailed { identity, reason } if self.is_bound(source, identity) => {
                Decision::Failed(reason.clone())
            }
            SourceEvent::BuildFailed { .. } => Decision::Ignore,
            SourceEvent::Unavailable { identity, reason } if self.is_bound(source, identity) => {
                self.standby = Some(StandbyReason::Unavailable {
                    reason: reason.clone(),
                });
                Decision::StandbyChanged
            }
            SourceEvent::Unavailable { identity, .. } => {
                if self.is_offered(source, identity) {
                    self.offer = None;
                }
                Decision::Ignore
            }
            SourceEvent::Disconnected { reason } => {
                if self.offer.as_ref().is_some_and(|o| o.source == source) {
                    self.offer = None;
                }
                if self.bound.as_ref().is_some_and(|b| b.source == source) {
                    self.standby = Some(StandbyReason::Disconnected {
                        reason: reason.clone(),
                    });
                    Decision::StandbyChanged
                } else {
                    Decision::Ignore
                }
            }
            SourceEvent::IdentityChanged {
                identity,
                identifier,
                version,
            } => self.identity_changed(source, identity, identifier, version),
        }
    }

    fn identity_changed(
        &mut self,
        source: &str,
        identity: &str,
        identifier: &str,
        version: &str,
    ) -> Decision {
        let follow = |same_identity| Follow {
            source: source.to_owned(),
            identity: identity.to_owned(),
            identifier: identifier.to_owned(),
            version: version.to_owned(),
            hint: None,
            same_identity,
        };
        if self.is_bound(source, identity) {
            // The source is back on the bound identity: play again, loading its plugin if
            // it changed meanwhile.
            self.standby = None;
            self.offer = None;
            return if self.identifier.as_deref() == Some(identifier) {
                Decision::StandbyChanged
            } else {
                Decision::Load(follow(true))
            };
        }
        let Some(bound) = &self.bound else {
            // Nothing hosted: nothing to lose by following.
            return Decision::Load(follow(false));
        };
        if self.pinned {
            return Decision::Ignore;
        }
        if self.auto_follow {
            return Decision::Load(follow(false));
        }
        let moved_on = bound.source == source;
        self.offer = Some(Offer {
            source: source.to_owned(),
            identity: identity.to_owned(),
            identifier: identifier.to_owned(),
            version: version.to_owned(),
        });
        if moved_on {
            // The source no longer works on what this slot plays.
            self.standby = Some(StandbyReason::MovedOn);
            Decision::StandbyChanged
        } else {
            Decision::Offered
        }
    }

    /// The user chose to follow the source: the identity on offer, if any.
    pub fn follow(&mut self) -> Option<Follow> {
        let offer = self.offer.take()?;
        Some(Follow {
            source: offer.source,
            identity: offer.identity,
            identifier: offer.identifier,
            version: offer.version,
            hint: None,
            same_identity: false,
        })
    }

    /// The user chose to stay with the build the slot has: out of standby, offer declined.
    pub fn stay(&mut self) {
        self.standby = None;
        self.offer = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rematch::Move;

    const STUDIO: &str = "Studio";

    fn build(identity: &str, version: &str) -> SourceEvent {
        SourceEvent::BuildReady {
            identity: identity.into(),
            identifier: format!("clap:{identity}"),
            version: version.into(),
            hint: None,
        }
    }

    fn switched(identity: &str) -> SourceEvent {
        SourceEvent::IdentityChanged {
            identity: identity.into(),
            identifier: format!("clap:{identity}"),
            version: "1".into(),
        }
    }

    fn bound_to(identity: &str) -> Binding {
        let mut binding = Binding::default();
        binding.loaded(STUDIO, identity, &format!("clap:{identity}"));
        binding
    }

    fn loads(decision: Decision) -> Follow {
        match decision {
            Decision::Load(follow) => follow,
            other => panic!("expected a load, got {other:?}"),
        }
    }

    #[test]
    fn builds_of_the_bound_identity_are_followed_with_their_hint() {
        let mut binding = bound_to("synth");
        let hint = MappingHint {
            moves: vec![Move { from: 1, to: 2 }],
            ..MappingHint::default()
        };
        let follow = loads(binding.on_event(
            STUDIO,
            &SourceEvent::BuildReady {
                identity: "synth".into(),
                identifier: "clap:synth".into(),
                version: "7".into(),
                hint: Some(hint.clone()),
            },
        ));
        assert!(follow.same_identity);
        assert_eq!((follow.version.as_str(), follow.hint), ("7", Some(hint)));
        // Another identity's builds aren't this slot's business.
        assert_eq!(
            binding.on_event(STUDIO, &build("drums", "1")),
            Decision::Ignore
        );
        // A failed build leaves the running one alone.
        assert_eq!(
            binding.on_event(
                STUDIO,
                &SourceEvent::BuildFailed {
                    identity: "synth".into(),
                    reason: "error[E0308]".into()
                }
            ),
            Decision::Failed("error[E0308]".into())
        );
        assert_eq!(binding.standby(), None);
    }

    #[test]
    fn a_closed_preview_or_a_lost_source_is_standby_until_a_build_comes() {
        let mut binding = bound_to("synth");
        let closed = SourceEvent::Unavailable {
            identity: "synth".into(),
            reason: "preview closed".into(),
        };
        assert_eq!(binding.on_event(STUDIO, &closed), Decision::StandbyChanged);
        assert!(matches!(
            binding.standby(),
            Some(StandbyReason::Unavailable { .. })
        ));
        loads(binding.on_event(STUDIO, &build("synth", "8")));
        binding.loaded(STUDIO, "synth", "clap:synth");
        assert_eq!(binding.standby(), None);
        let lost = SourceEvent::Disconnected {
            reason: "Studio quit".into(),
        };
        assert_eq!(binding.on_event("Elsewhere", &lost), Decision::Ignore);
        assert_eq!(binding.on_event(STUDIO, &lost), Decision::StandbyChanged);
        // Staying plays the last build again.
        binding.stay();
        assert_eq!(binding.standby(), None);
    }

    #[test]
    fn another_identity_is_asked_about_unless_auto_follow_is_on() {
        let mut binding = bound_to("synth");
        assert_eq!(
            binding.on_event(STUDIO, &switched("drums")),
            Decision::StandbyChanged
        );
        assert_eq!(binding.standby(), Some(&StandbyReason::MovedOn));
        assert_eq!(binding.offer().unwrap().identity, "drums");
        // A newer build of the offer is what Follow loads.
        assert_eq!(
            binding.on_event(STUDIO, &build("drums", "2")),
            Decision::Ignore
        );
        let follow = binding.follow().unwrap();
        assert_eq!(
            (follow.identity.as_str(), follow.version.as_str()),
            ("drums", "2")
        );
        assert!(!follow.same_identity);
        binding.loaded(STUDIO, "drums", "clap:drums");
        assert_eq!((binding.standby(), binding.offer()), (None, None));

        let mut auto = bound_to("synth");
        auto.auto_follow = true;
        assert!(!loads(auto.on_event(STUDIO, &switched("drums"))).same_identity);

        let mut pinned = bound_to("synth");
        pinned.pinned = true;
        assert_eq!(
            pinned.on_event(STUDIO, &switched("drums")),
            Decision::Ignore
        );
        assert_eq!(pinned.standby(), None);
    }

    #[test]
    fn the_source_coming_back_to_the_bound_identity_ends_standby() {
        let mut binding = bound_to("synth");
        binding.on_event(STUDIO, &switched("drums"));
        // Back to "synth", same plugin: play again.
        assert_eq!(
            binding.on_event(STUDIO, &switched("synth")),
            Decision::StandbyChanged
        );
        assert_eq!((binding.standby(), binding.offer()), (None, None));
        // Back with another plugin for it: load it, as the same identity.
        binding.on_event(STUDIO, &switched("drums"));
        let renamed = SourceEvent::IdentityChanged {
            identity: "synth".into(),
            identifier: "clap:synth-v2".into(),
            version: "9".into(),
        };
        assert!(loads(binding.on_event(STUDIO, &renamed)).same_identity);
    }

    #[test]
    fn the_slot_state_follows_what_it_hosts() {
        assert_eq!(SlotState::of(false, false, false, false), SlotState::Empty);
        assert_eq!(
            SlotState::of(false, true, true, true),
            SlotState::Placeholder
        );
        assert_eq!(SlotState::of(true, false, true, true), SlotState::Standby);
        assert_eq!(
            SlotState::of(true, false, false, true),
            SlotState::Reloading
        );
        assert_eq!(SlotState::of(true, false, false, false), SlotState::Live);
    }

    #[test]
    fn another_source_offers_without_interrupting_and_an_empty_slot_just_follows() {
        let mut binding = Binding::default();
        binding.loaded("Installed", "clap:verb", "clap:verb");
        assert_eq!(
            binding.on_event(STUDIO, &switched("synth")),
            Decision::Offered
        );
        assert_eq!(
            binding.standby(),
            None,
            "the installed plugin keeps playing"
        );
        assert!(binding.follow().is_some());

        let mut empty = Binding::default();
        assert!(!loads(empty.on_event(STUDIO, &switched("synth"))).same_identity);
    }

    #[test]
    fn another_source_naming_the_same_identity_is_not_the_slots_source() {
        // Sources that host plugins by identifier name the same identity for one plugin.
        let mut binding = Binding::default();
        binding.loaded("Installed", "clap:verb", "clap:verb");
        let gone = SourceEvent::Unavailable {
            identity: "clap:verb".into(),
            reason: "preview closed".into(),
        };
        let failed = SourceEvent::BuildFailed {
            identity: "clap:verb".into(),
            reason: "error[E0308]".into(),
        };
        for event in [&build("clap:verb", "2"), &failed, &gone] {
            assert_eq!(binding.on_event(STUDIO, event), Decision::Ignore);
        }
        assert_eq!(
            binding.standby(),
            None,
            "the installed plugin keeps playing"
        );
        // The other source turning to that identity is an offer like any other.
        assert_eq!(
            binding.on_event(STUDIO, &switched("clap:verb")),
            Decision::Offered
        );
        assert_eq!(binding.offer().unwrap().source, STUDIO);
        // Its builds and its withdrawal act on the offer, not on what plays.
        assert_eq!(
            binding.on_event(STUDIO, &build("clap:verb", "3")),
            Decision::Ignore
        );
        assert_eq!(binding.offer().unwrap().version, "3");
        assert_eq!(binding.on_event("Elsewhere", &gone), Decision::Ignore);
        assert!(binding.offer().is_some());
        assert_eq!(binding.on_event(STUDIO, &gone), Decision::Ignore);
        assert_eq!((binding.offer(), binding.standby()), (None, None));
    }

    #[test]
    fn rebinding_moves_the_identity_to_the_source_that_now_builds_it() {
        let mut binding = Binding::default();
        binding.rebind("Development build");
        assert_eq!(binding.bound(), None);
        binding.loaded("Installed", "clap:verb", "clap:verb");
        binding.rebind("Development build");
        assert!(
            loads(binding.on_event("Development build", &build("clap:verb", "2"))).same_identity
        );
        assert_eq!(
            binding.on_event("Installed", &build("clap:verb", "2")),
            Decision::Ignore
        );
    }

    #[test]
    fn unbinding_keeps_the_users_settings() {
        let mut settled = bound_to("synth");
        settled.auto_follow = true;
        settled.unbound();
        assert!(settled.auto_follow && settled.bound().is_none());
    }
}
