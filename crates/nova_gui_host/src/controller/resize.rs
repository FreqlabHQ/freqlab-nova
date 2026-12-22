use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use dpi::LogicalSize;
use nova_plugin_api::{GuiResizeHints, GuiSize, GuiSizeUnit, HostGui, PluginResult};

use crate::quirks::{self, ResizeAnswer};
use crate::units::{DpiConverter, size_unit_from_u8, size_unit_to_u8};

use super::GuiSizeLimits;

pub(super) struct HostGuiLayout {
    /// The size CLAP layout queries read without entering the GUI runtime (not a copy of
    /// the runtime's state).
    accepted_size: AtomicGuiSize,
    /// Counts `set_size` calls, so a resize request can tell whether the host sized the
    /// editor during it (`quirks::resize_answer`) without holding the runtime lock.
    accepted_size_revision: AtomicU64,
    /// plugin.toml's limits and policy, in logical pixels. Hosts that count physical pixels
    /// (Windows and Linux CLAP, VST3 on Windows) get them multiplied by the host's scale.
    limits: GuiSizeLimits,
    resize_policy: GuiResizePolicy,
    host_size_unit: AtomicU8,
    /// The host's scale factor (`set_scale`), as f64 bits.
    scale: AtomicU64,
    /// The user's zoom (`nova.window.setUserScale`), as f64 bits: the limits grow with it,
    /// so a zoomed page gets as much room as an unzoomed one.
    user_scale: AtomicU64,
}

/// The editor's size policy and the size the host last accepted, shared between the
/// controller, host queries and the editor (which asks for resizes through it).
#[derive(Debug, Clone)]
pub struct GuiResizeHandle {
    pub(super) layout: Arc<HostGuiLayout>,
}

/// The size, limits and scales; reads are relaxed atomics, never a lock.
impl std::fmt::Debug for HostGuiLayout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostGuiLayout")
            .field("accepted_size", &self.accepted_size())
            .field("limits", &self.limits)
            .field("resize_policy", &self.resize_policy)
            .field("host_size_unit", &self.host_size_unit())
            .field("scale", &self.scale())
            .field("user_scale", &self.user_scale())
            .finish_non_exhaustive()
    }
}

impl HostGuiLayout {
    pub(super) fn new(
        size: GuiSize,
        limits: GuiSizeLimits,
        resize_policy: GuiResizePolicy,
    ) -> Self {
        let size = limits.clamp(size);
        Self {
            accepted_size: AtomicGuiSize::new(size),
            accepted_size_revision: AtomicU64::new(0),
            limits,
            resize_policy,
            host_size_unit: AtomicU8::new(size_unit_to_u8(GuiSizeUnit::PhysicalPixels)),
            scale: AtomicU64::new(1.0f64.to_bits()),
            user_scale: AtomicU64::new(1.0f64.to_bits()),
        }
    }

    fn user_scale(&self) -> f64 {
        f64::from_bits(self.user_scale.load(Ordering::Relaxed))
    }

    pub(super) fn set_user_scale(&self, user_scale: f64) {
        self.user_scale
            .store(user_scale.to_bits(), Ordering::Relaxed);
    }

    pub(super) fn scale(&self) -> f64 {
        f64::from_bits(self.scale.load(Ordering::Relaxed))
    }

    /// Takes the host's new scale factor. Where the host counts physical pixels, the
    /// accepted size grows or shrinks with it, so the editor keeps its logical size (a
    /// host asks `get_size` after `set_scale`).
    pub(super) fn set_scale(&self, scale: f64) {
        let previous = f64::from_bits(self.scale.swap(scale.to_bits(), Ordering::Relaxed));
        if self.host_size_unit() == GuiSizeUnit::LogicalPoints || previous == scale {
            return;
        }
        let ratio = scale / previous;
        let size = self.accepted_size();
        self.store_accepted_size(self.clamp_size(scale_size(size, ratio)));
    }

    fn host_units_per_logical_pixel(&self) -> f64 {
        match self.host_size_unit() {
            GuiSizeUnit::PhysicalPixels => self.scale(),
            GuiSizeUnit::LogicalPoints => 1.0,
        }
    }

    pub(super) fn accepted_size(&self) -> GuiSize {
        self.accepted_size.load()
    }

    pub(super) fn clamp_size(&self, size: GuiSize) -> GuiSize {
        let factor = self.host_units_per_logical_pixel() * self.user_scale();
        self.resize_policy.scaled(factor).constrain(
            size,
            self.accepted_size(),
            self.limits.scaled(factor),
        )
    }

    pub(super) fn clamp_logical_size(&self, size: LogicalSize<f64>) -> LogicalSize<f64> {
        let dpi = DpiConverter::with_host_size_unit(self.scale(), self.host_size_unit());
        // Resize commands come in the page's logical pixels: they are clamped in host units,
        // where the limits compare with what host callbacks see.
        let physical = dpi.logical_size_to_gui(size);
        let clamped = self.clamp_size(physical);
        dpi.gui_size_to_logical(clamped)
    }

    pub(super) fn set_host_size_unit(&self, unit: GuiSizeUnit) {
        self.host_size_unit
            .store(size_unit_to_u8(unit), Ordering::Relaxed);
    }

    pub(super) fn host_size_unit(&self) -> GuiSizeUnit {
        size_unit_from_u8(self.host_size_unit.load(Ordering::Relaxed))
    }

    pub(super) fn store_accepted_size(&self, size: GuiSize) {
        self.accepted_size.store(size);
        self.accepted_size_revision.fetch_add(1, Ordering::Relaxed);
    }

    fn accepted_size_revision(&self) -> u64 {
        self.accepted_size_revision.load(Ordering::Relaxed)
    }

    pub(super) fn can_resize(&self) -> bool {
        self.resize_policy.can_resize()
    }

    pub(super) fn resize_hints(&self) -> GuiResizeHints {
        self.resize_policy.resize_hints()
    }
}

impl GuiResizeHandle {
    /// `resizable: false` pins the editor to `initial_size`. `keep_aspect_ratio` keeps every
    /// size at the initial width:height ratio, and tells the host so.
    pub fn new(
        initial_size: GuiSize,
        limits: GuiSizeLimits,
        resizable: bool,
        keep_aspect_ratio: bool,
    ) -> Self {
        let policy = if !resizable {
            GuiResizePolicy::Fixed(initial_size)
        } else if keep_aspect_ratio {
            GuiResizePolicy::aspect(initial_size)
        } else {
            GuiResizePolicy::Free
        };
        Self {
            layout: Arc::new(HostGuiLayout::new(initial_size, limits, policy)),
        }
    }

    /// Whether the host counts physical pixels or logical points.
    pub fn host_size_unit(&self) -> GuiSizeUnit {
        self.layout.host_size_unit()
    }

    /// Conversion between the host's sizes and logical ones at the host's current scale.
    pub fn dpi_converter(&self) -> DpiConverter {
        DpiConverter::with_host_size_unit(self.layout.scale(), self.layout.host_size_unit())
    }

    /// The editor size the host last accepted, in logical pixels: what a plugin saves
    /// with its session, the same on any display.
    pub fn current_size(&self) -> GuiSize {
        scale_size(
            self.layout.accepted_size(),
            1.0 / self.layout.host_units_per_logical_pixel(),
        )
    }

    /// Sets the size (logical pixels) the host gets when it next asks (a session restore),
    /// clamped to the limits and resize policy; returns the size kept, in logical pixels.
    /// An open editor isn't resized by it.
    pub fn restore_size(&self, size: GuiSize) -> GuiSize {
        let factor = self.layout.host_units_per_logical_pixel();
        let size = self.layout.clamp_size(scale_size(size, factor));
        self.layout.store_accepted_size(size);
        scale_size(size, 1.0 / factor)
    }

    /// Takes the user's editor zoom: the size limits (and a fixed size) are multiplied by
    /// it, so a page zoomed to 150 % may grow to 150 % of `max_size` and never gets less
    /// room than `min_size` in its own pixels.
    /// The page asks for the new window size itself.
    pub fn set_user_scale(&self, user_scale: f64) {
        if user_scale.is_finite() && user_scale > 0.0 {
            self.layout.set_user_scale(user_scale);
        }
    }

    pub(super) fn set_host_size_unit(&self, unit: GuiSizeUnit) {
        self.layout.set_host_size_unit(unit);
    }

    /// Asks the host for a new editor size (logical pixels, clamped to the limits) from the
    /// editor's own event path, and returns the size the editor now has. `apply` resizes the
    /// editor's view when the host accepts without calling `set_size` itself.
    ///
    /// `GuiResizeHandle` is `Send + Sync` so command registration can share it, but this
    /// method enters the host's GUI extension: call it on the GUI thread only, from an
    /// editor event or command, never from inside a host callback.
    ///
    /// # Errors
    ///
    /// The host refused the request without sizing the editor (its error, and the last
    /// accepted size stands), or `apply` failed.
    pub fn request_resize(
        &self,
        requested: LogicalSize<f64>,
        host_gui: &dyn HostGui,
        apply: impl FnOnce(LogicalSize<f64>) -> PluginResult<()>,
    ) -> PluginResult<LogicalSize<f64>> {
        let scale = self.layout.scale();
        let logical_size = self.layout.clamp_logical_size(requested);
        let dpi = DpiConverter::with_host_size_unit(scale, self.layout.host_size_unit());
        let gui_size = dpi.logical_size_to_gui(logical_size);

        let previous_revision = self.layout.accepted_size_revision();
        let answer = host_gui.request_resize(gui_size);
        let set_size_was_called = self.layout.accepted_size_revision() != previous_revision;

        match quirks::resize_answer(set_size_was_called, answer) {
            ResizeAnswer::HostSizedIt => Ok(dpi.gui_size_to_logical(self.layout.accepted_size())),
            // Nothing was moved, so there is nothing to roll back: the last size the host
            // confirmed stands.
            ResizeAnswer::Refused(error) => Err(error),
            ResizeAnswer::ApplyOurselves => {
                apply(logical_size)?;
                self.layout.store_accepted_size(gui_size);
                Ok(logical_size)
            }
        }
    }
}

struct AtomicGuiSize(AtomicU64);

impl AtomicGuiSize {
    fn new(size: GuiSize) -> Self {
        Self(AtomicU64::new(pack_size(size)))
    }

    fn load(&self) -> GuiSize {
        unpack_size(self.0.load(Ordering::Relaxed))
    }

    fn store(&self, size: GuiSize) {
        self.0.store(pack_size(size), Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum GuiResizePolicy {
    Free,
    /// Not resizable: always this size.
    Fixed(GuiSize),
    /// Resizable, keeping `width:height` (reduced).
    Aspect {
        width: u32,
        height: u32,
    },
}

impl GuiResizePolicy {
    pub(super) fn aspect(size: GuiSize) -> Self {
        let divisor = gcd(size.width, size.height).max(1);
        if size.width == 0 || size.height == 0 {
            return Self::Free;
        }
        Self::Aspect {
            width: size.width / divisor,
            height: size.height / divisor,
        }
    }

    /// The policy in host units: a fixed size is in logical pixels like the limits.
    fn scaled(self, factor: f64) -> Self {
        match self {
            Self::Fixed(size) => Self::Fixed(scale_size(size, factor)),
            other => other,
        }
    }

    fn can_resize(self) -> bool {
        !matches!(self, Self::Fixed(_))
    }

    fn resize_hints(self) -> GuiResizeHints {
        let (aspect_ratio_width, aspect_ratio_height) = match self {
            Self::Aspect { width, height } => (width, height),
            _ => (0, 0),
        };
        GuiResizeHints {
            can_resize_horizontally: self.can_resize(),
            can_resize_vertically: self.can_resize(),
            preserve_aspect_ratio: matches!(self, Self::Aspect { .. }),
            aspect_ratio_width,
            aspect_ratio_height,
        }
    }

    /// The nearest size this policy accepts. With a fixed ratio, the side the host moved
    /// further (relative to `current`) decides the scale, so dragging either edge works.
    fn constrain(self, size: GuiSize, current: GuiSize, limits: GuiSizeLimits) -> GuiSize {
        match self {
            Self::Free => limits.clamp(size),
            Self::Fixed(fixed) => fixed,
            Self::Aspect { width, height } => {
                let (aw, ah) = (width as f64, height as f64);
                let by_width = size.width as f64 / aw;
                let by_height = size.height as f64 / ah;
                let width_moved = (size.width as f64 - current.width as f64).abs() / aw;
                let height_moved = (size.height as f64 - current.height as f64).abs() / ah;
                let scale = if width_moved >= height_moved {
                    by_width
                } else {
                    by_height
                };
                let lowest = (limits.min.width as f64 / aw).max(limits.min.height as f64 / ah);
                let highest = (limits.max.width as f64 / aw).min(limits.max.height as f64 / ah);
                // Limits that admit no size at this ratio: prefer the minimum.
                let scale = scale.min(highest).max(lowest);
                GuiSize {
                    width: (aw * scale).round() as u32,
                    height: (ah * scale).round() as u32,
                }
            }
        }
    }
}

pub(crate) fn scale_size(size: GuiSize, factor: f64) -> GuiSize {
    GuiSize {
        width: (size.width as f64 * factor).round() as u32,
        height: (size.height as f64 * factor).round() as u32,
    }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn pack_size(size: GuiSize) -> u64 {
    ((size.width as u64) << 32) | size.height as u64
}

fn unpack_size(size: u64) -> GuiSize {
    GuiSize {
        width: (size >> 32) as u32,
        height: size as u32,
    }
}
