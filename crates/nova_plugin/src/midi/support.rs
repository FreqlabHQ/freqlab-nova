//! A plugin's opt-in to MIDI-CI answered by Nova: the hooks it implements
//! ([`MidiCiHandler`]) and the value [`Dsp::MIDI_CI`] holds ([`MidiCiSupport`]).

use super::{MidiCi, PropertyContext, PropertyStatus, ci};
use crate::{DataMap, Dsp};

/// What a plugin answers MIDI-CI with when Nova runs the responder for it
/// ([`Dsp::MIDI_CI`]). Every method has a default, so a plugin that only wants discovery
/// and process inquiry writes `impl MidiCiHandler for MyDsp {}`.
pub trait MidiCiHandler: Dsp {
    /// `[audio-thread]` A MIDI-CI initiator switched one of the plugin's
    /// [profiles](MidiCi::profiles) on or off, delivered at the start of a block. A DSP
    /// created later (reactivation) is told again about every profile that is on.
    fn profile_changed(&mut self, profile: ci::Profile, enabled: bool) {
        let _ = (profile, enabled);
    }

    /// `[background-thread]` The answer to a profile details inquiry (MIDI-CI 1.2 section
    /// 7.6) for `profile` and inquiry `target`: the profile's own data, empty (the
    /// default) when there is none.
    fn profile_details(profile: ci::Profile, target: u8) -> Vec<u8> {
        let _ = (profile, target);
        Vec::new()
    }

    /// `[background-thread]` The value of `resource`, one of [`MidiCi::properties`], for a
    /// property get or a subscriber's update: JSON (UTF-8 is fine: Nova escapes anything
    /// outside 7-bit ASCII). `context` holds the plugin data and parameter values. The
    /// default answers [`PropertyStatus::NOT_FOUND`]. Runs on the background worker, so it
    /// may allocate.
    ///
    /// # Errors
    ///
    /// The [`PropertyStatus`] the inquiring device is answered with instead of a value:
    /// [`PropertyStatus::NOT_FOUND`] for a resource the plugin doesn't serve.
    fn property(resource: &str, context: &PropertyContext<'_>) -> Result<Vec<u8>, PropertyStatus> {
        let _ = (resource, context);
        Err(PropertyStatus::NOT_FOUND)
    }

    /// `[main-thread]` A MIDI-CI device set `resource` (one of
    /// [`MidiCi::properties`]) to `value` (JSON): apply it to `data`, the plugin data.
    /// When `data` changed, Nova keeps it as the plugin data (saved with the session,
    /// prepared for the DSP by [`Dsp::prepare_data`], shown to the editor) and sends the
    /// new value to the resource's subscribers. `Err` refuses it
    /// ([`PropertyStatus::BAD_REQUEST`] for bad data; the default,
    /// [`PropertyStatus::NOT_ALLOWED`], for a resource that can't be set).
    ///
    /// # Errors
    ///
    /// The [`PropertyStatus`] the device is answered with when the value isn't applied;
    /// the plugin data then stays as it was.
    fn set_property(
        resource: &str,
        value: &[u8],
        data: &mut DataMap,
    ) -> Result<(), PropertyStatus> {
        let _ = (resource, value, data);
        Err(PropertyStatus::NOT_ALLOWED)
    }
}

/// The handler's hooks off the audio thread, as plain functions.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy)]
pub(crate) struct PropertyHooks {
    pub(crate) get: fn(&str, &PropertyContext<'_>) -> Result<Vec<u8>, PropertyStatus>,
    pub(crate) set: fn(&str, &[u8], &mut DataMap) -> Result<(), PropertyStatus>,
    pub(crate) details: fn(ci::Profile, u8) -> Vec<u8>,
}

/// MIDI-CI for a plugin: its [`MidiCi`] configuration and its [`MidiCiHandler`], as
/// [`Dsp::MIDI_CI`] holds them:
///
/// ```ignore
/// const MIDI_CI: Option<MidiCiSupport<Self>> = Some(MidiCiSupport::new(MidiCi::new(DEVICE)));
/// ```
///
/// A constant of function pointers rather than a second associated type, so a plugin
/// without MIDI-CI writes nothing and the audio thread's profile call is a direct call.
pub struct MidiCiSupport<D: ?Sized> {
    config: MidiCi,
    #[cfg(not(target_family = "wasm"))]
    pub(crate) hooks: PropertyHooks,
    #[cfg(not(target_family = "wasm"))]
    pub(crate) profile_changed: fn(&mut D, ci::Profile, bool),
    /// The web build has no host to speak MIDI-CI with, so there the value only records
    /// the configuration.
    #[cfg(target_family = "wasm")]
    handler: std::marker::PhantomData<fn(&mut D)>,
}

impl<D: MidiCiHandler> MidiCiSupport<D> {
    /// MIDI-CI as `config` describes it, answered by `D`'s [`MidiCiHandler`].
    pub const fn new(config: MidiCi) -> Self {
        Self {
            config,
            #[cfg(not(target_family = "wasm"))]
            hooks: PropertyHooks {
                get: D::property,
                set: D::set_property,
                details: D::profile_details,
            },
            #[cfg(not(target_family = "wasm"))]
            profile_changed: D::profile_changed,
            #[cfg(target_family = "wasm")]
            handler: std::marker::PhantomData,
        }
    }
}

impl<D: ?Sized> MidiCiSupport<D> {
    /// The device identity, profiles and properties Nova answers with.
    pub const fn config(&self) -> &MidiCi {
        &self.config
    }
}

impl<D: ?Sized> Clone for MidiCiSupport<D> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<D: ?Sized> Copy for MidiCiSupport<D> {}

impl<D: ?Sized> std::fmt::Debug for MidiCiSupport<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MidiCiSupport")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}
