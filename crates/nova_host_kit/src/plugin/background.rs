//! Loading a plugin out of process without waiting for it: the helper starts and loads
//! the plugin on a thread of the host's own, so the host's main thread (a DAW's interface)
//! goes on meanwhile. In process there is no such thing: plugin formats create and
//! initialise a plugin on the host's main thread.

use std::thread::JoinHandle;

use nova_plugin_host::{HostError, PluginDescription, RemotePlugin};

use super::{Isolation, LoadOptions, LoadedPlugin, remote_options};

/// A plugin loading in its helper ([`LoadedPlugin::load_in_background`]). Dropped before
/// it finishes, the load is abandoned: the thread ends once the helper answers or times
/// out, and the helper with it.
pub struct BackgroundLoad {
    description: PluginDescription,
    thread: Option<JoinHandle<Result<RemotePlugin, HostError>>>,
}

impl std::fmt::Debug for BackgroundLoad {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackgroundLoad")
            .field("name", &self.description.name)
            .field("finished", &self.is_finished())
            .finish()
    }
}

impl LoadedPlugin {
    /// Starts loading `description` out of process on a thread of its own, as
    /// [`load`](Self::load) would; [`BackgroundLoad::finish`] picks it up.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] for `options` that aren't out of process or have no
    /// helper, [`HostError::Recursion`] when the recursion guard refuses the plugin, and
    /// the system's error when the thread can't be started.
    pub fn load_in_background(
        description: &PluginDescription,
        options: &LoadOptions,
    ) -> Result<BackgroundLoad, HostError> {
        if options.isolation != Isolation::OutOfProcess {
            return Err(HostError::InvalidArgument(
                "only a plugin out of process loads in the background".into(),
            ));
        }
        if let Some(chain) = &options.chain {
            chain.child(&description.id).map_err(HostError::Recursion)?;
        }
        let remote = remote_options(description, options)?;
        let (wanted, host) = (description.clone(), options.host.clone());
        let thread = std::thread::Builder::new()
            .name("nova-plugin-load".into())
            .spawn(move || RemotePlugin::load(&wanted, &host, remote))
            .map_err(|error| HostError::Remote(format!("couldn't start loading: {error}")))?;
        Ok(BackgroundLoad {
            description: description.clone(),
            thread: Some(thread),
        })
    }
}

impl BackgroundLoad {
    /// The plugin loading.
    pub fn description(&self) -> &PluginDescription {
        &self.description
    }

    /// Whether the helper has answered: [`finish`](Self::finish) then returns at once.
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// The loaded plugin, waiting for it if it isn't [finished](Self::is_finished).
    ///
    /// # Errors
    ///
    /// As [`LoadedPlugin::load`] out of process.
    pub fn finish(mut self) -> Result<LoadedPlugin, HostError> {
        let thread = self
            .thread
            .take()
            .ok_or_else(|| HostError::Remote("the load was already picked up".into()))?;
        let remote = thread
            .join()
            .map_err(|_| HostError::Remote("loading stopped unexpectedly".into()))??;
        Ok(LoadedPlugin::from_remote(&self.description, remote))
    }
}

impl Drop for BackgroundLoad {
    fn drop(&mut self) {
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            // Left to end on its own: inside a plugin (a rack), the library stays loaded
            // for it, as a host may unload the plugin before the helper answers.
            crate::keep_code_loaded();
        }
    }
}
