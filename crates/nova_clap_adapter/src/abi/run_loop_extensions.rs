//! CLAP timer-support and posix-fd-support (plugin side): the host's run loop calling back
//! for the timers and fds registered through `HostRunLoop`.

use clap_sys::ext::posix_fd_support::{clap_plugin_posix_fd_support, clap_posix_fd_flags};
use clap_sys::ext::timer_support::clap_plugin_timer_support;
use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;

use super::ffi::ffi_unit;
use super::{PluginInstanceState, Via};
use crate::convert::POSIX_FD_FLAGS;
use nova_plugin_api::PosixFdFlags;

pub(super) static TIMER_SUPPORT: clap_plugin_timer_support = clap_plugin_timer_support {
    on_timer: Some(timer_support_on_timer),
};

pub(super) static POSIX_FD_SUPPORT: clap_plugin_posix_fd_support = clap_plugin_posix_fd_support {
    on_fd: Some(posix_fd_support_on_fd),
};

unsafe extern "C" fn timer_support_on_timer(plugin: *const clap_plugin, timer_id: clap_id) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let timer_support = unsafe {
            PluginInstanceState::extension(
                plugin,
                "timer_support.on_timer",
                Via::MainThread,
                |runtime| runtime.timer_support.as_ref(),
            )
        };
        if let Some((_, timer_support)) = timer_support {
            timer_support.on_timer(timer_id);
        }
    })
}

unsafe extern "C" fn posix_fd_support_on_fd(
    plugin: *const clap_plugin,
    fd: i32,
    flags: clap_posix_fd_flags,
) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let posix_fd_support = unsafe {
            PluginInstanceState::extension(
                plugin,
                "posix_fd_support.on_fd",
                Via::MainThread,
                |runtime| runtime.posix_fd_support.as_ref(),
            )
        };
        if let Some((_, posix_fd_support)) = posix_fd_support {
            posix_fd_support.on_fd(
                fd,
                PosixFdFlags::from_bits_truncate(POSIX_FD_FLAGS.to_core(flags)),
            );
        }
    })
}
