/// A created (not shown) editor's CLAP GUI extension; see
/// [`ClapTestHost::with_gui`](super::ClapTestHost::with_gui).
pub struct GuiProbe<'a> {
    pub(super) gui: &'a clap_sys::ext::gui::clap_plugin_gui,
    pub(super) plugin: *const clap_sys::plugin::clap_plugin,
}

impl std::fmt::Debug for GuiProbe<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuiProbe")
            .field("plugin", &self.plugin)
            .finish_non_exhaustive()
    }
}

impl GuiProbe<'_> {
    /// `gui.get_size`.
    pub fn size(&self) -> Option<(u32, u32)> {
        let (mut width, mut height) = (0, 0);
        // SAFETY: the plugin's GUI extension, with out-pointers to locals.
        unsafe { (self.gui.get_size?)(self.plugin, &mut width, &mut height) }
            .then_some((width, height))
    }

    /// `gui.can_resize`.
    pub fn can_resize(&self) -> bool {
        // SAFETY: as in `size`.
        self.gui
            .can_resize
            .is_some_and(|can_resize| unsafe { can_resize(self.plugin) })
    }

    /// `gui.get_resize_hints`.
    pub fn resize_hints(&self) -> Option<clap_sys::ext::gui::clap_gui_resize_hints> {
        let mut hints = clap_sys::ext::gui::clap_gui_resize_hints {
            can_resize_horizontally: false,
            can_resize_vertically: false,
            preserve_aspect_ratio: false,
            aspect_ratio_width: 0,
            aspect_ratio_height: 0,
        };
        // SAFETY: as in `size`.
        unsafe { (self.gui.get_resize_hints?)(self.plugin, &mut hints) }.then_some(hints)
    }

    /// `gui.adjust_size`: the nearest size the editor accepts.
    pub fn adjust_size(&self, width: u32, height: u32) -> Option<(u32, u32)> {
        let (mut width, mut height) = (width, height);
        // SAFETY: as in `size`.
        unsafe { (self.gui.adjust_size?)(self.plugin, &mut width, &mut height) }
            .then_some((width, height))
    }

    /// `gui.set_scale`.
    pub fn set_scale(&self, scale: f64) -> bool {
        // SAFETY: as in `size`.
        self.gui
            .set_scale
            .is_some_and(|set_scale| unsafe { set_scale(self.plugin, scale) })
    }
}
