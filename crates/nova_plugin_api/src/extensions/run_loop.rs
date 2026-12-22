use crate::PosixFdFlags;

/// Timers registered through
/// [`HostRunLoop::register_timer`](crate::HostRunLoop::register_timer) firing.
pub trait PluginTimerSupportExtension: Send + Sync + 'static {
    /// `[main-thread]`
    fn on_timer(&self, timer_id: u32);
}

/// An fd registered through [`HostRunLoop::register_fd`](crate::HostRunLoop::register_fd)
/// is ready.
pub trait PluginPosixFdSupportExtension: Send + Sync + 'static {
    /// `[main-thread]`
    fn on_fd(&self, fd: i32, flags: PosixFdFlags);
}
