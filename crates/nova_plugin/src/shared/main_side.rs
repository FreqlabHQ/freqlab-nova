//! The plugin's main-thread side (`Dsp::main_thread`) and what reaches it.

use std::sync::atomic::AtomicBool;

use parking_lot::Mutex;

use crate::plugin_dsp::Message;

/// Messages from the DSP that can wait for the main thread's next callback (about 50 ms
/// away): a few per block for several blocks.
const FROM_DSP_CAPACITY: usize = 256;

pub(crate) struct MainSide {
    /// The plugin's [`MainThread`](crate::MainThread). Only the main thread locks it: on
    /// its callbacks, and for host menus.
    pub(crate) plugin: Mutex<Option<Box<dyn crate::MainThread>>>,
    /// Messages from the DSP (`Block::send_to_main`).
    pub(crate) from_dsp: nova_sync::SpscRing<Message>,
    /// The plugin has a main-thread side: the worker asks the host for main-thread
    /// callbacks, one at a time (`callback_pending` until `on_main_thread` runs).
    pub(crate) idle_wanted: AtomicBool,
    pub(crate) callback_pending: AtomicBool,
    /// Plugin data the main-thread side set (`MainContext::set_data`), applied when its
    /// callback returns.
    pub(crate) pending_data: Mutex<Option<crate::DataMap>>,
}

impl MainSide {
    pub(crate) fn new() -> Self {
        Self {
            plugin: Mutex::new(None),
            from_dsp: nova_sync::SpscRing::new(FROM_DSP_CAPACITY),
            idle_wanted: AtomicBool::new(false),
            callback_pending: AtomicBool::new(false),
            pending_data: Mutex::new(None),
        }
    }
}
