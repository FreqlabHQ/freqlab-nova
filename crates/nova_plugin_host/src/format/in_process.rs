//! A plugin of any format in this process, with its embedded editor.

use std::path::Path;

use raw_window_handle::RawWindowHandle;

use super::{FormatInstance, HostedPlugin};
use crate::description::PluginDescription;
use crate::error::HostError;
use crate::gui::{GuiApi, GuiResizeHints};
use crate::host::HostInfo;
use crate::instance::{ClapInstance, Tail};

/// A plugin of any format in this process, with its embedded editor: what the formats
/// name differently (editor, tail) under one name each. Main thread only.
///
/// The format's own type stays reachable ([`instance`](Self::instance)) for calls only
/// one format has.
#[derive(Debug)]
pub struct InProcessPlugin {
    /// An Audio Unit's editor is a view the host holds; the other formats keep theirs.
    /// Declared first, so that it closes before its plugin goes.
    #[cfg(target_os = "macos")]
    au_editor: Option<crate::au::AuGui>,
    instance: FormatInstance,
}

impl From<FormatInstance> for InProcessPlugin {
    fn from(instance: FormatInstance) -> Self {
        Self {
            instance,
            #[cfg(target_os = "macos")]
            au_editor: None,
        }
    }
}

impl From<ClapInstance> for InProcessPlugin {
    fn from(instance: ClapInstance) -> Self {
        FormatInstance::Clap(instance).into()
    }
}

#[cfg(target_os = "macos")]
fn whole((width, height): (f64, f64)) -> (u32, u32) {
    (width.round() as u32, height.round() as u32)
}

impl InProcessPlugin {
    /// [`FormatInstance::load`], wrapped.
    ///
    /// # Errors
    ///
    /// As [`FormatInstance::load`].
    pub fn load(description: &PluginDescription, host: &HostInfo) -> Result<Self, HostError> {
        FormatInstance::load(description, host).map(Self::from)
    }

    /// [`FormatInstance::load_from`], wrapped.
    ///
    /// # Errors
    ///
    /// As [`FormatInstance::load_from`].
    pub fn load_from(
        path: &Path,
        description: &PluginDescription,
        host: &HostInfo,
    ) -> Result<Self, HostError> {
        FormatInstance::load_from(path, description, host).map(Self::from)
    }

    /// The plugin as its format's own type.
    pub fn instance(&self) -> &FormatInstance {
        &self.instance
    }

    /// The plugin as its format's own type, mutably.
    pub fn instance_mut(&mut self) -> &mut FormatInstance {
        &mut self.instance
    }

    /// The plugin behind the interface every format shares.
    pub fn hosted(&self) -> &dyn HostedPlugin {
        self.instance.hosted()
    }

    /// The plugin behind the interface every format shares, mutably.
    pub fn hosted_mut(&mut self) -> &mut dyn HostedPlugin {
        self.instance.hosted_mut()
    }

    /// The tail, as [`HostedPlugin::tail`] gives it (`sample_rate` turns an Audio Unit's
    /// seconds and LV2's default into samples).
    pub fn tail(&self, sample_rate: f64) -> Option<Tail> {
        self.hosted().tail(sample_rate)
    }

    /// Callbacks the plugin made from a thread its format doesn't allow, as the host
    /// counts them (CLAP, debug builds).
    pub fn thread_violations(&self) -> u32 {
        match &self.instance {
            FormatInstance::Clap(plugin) => plugin
                .thread_violations()
                .iter()
                .map(|violation| violation.count)
                .sum(),
            _ => 0,
        }
    }

    /// Whether the plugin offers an editor this host can embed.
    pub fn has_editor(&self) -> bool {
        match &self.instance {
            FormatInstance::Clap(plugin) => plugin.has_gui(),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.has_gui(),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(plugin) => plugin.has_gui(),
            FormatInstance::Lv2(plugin) => plugin.has_gui(),
        }
    }

    /// Whether the editor opens in a window of its own rather than in the parent it is
    /// given (an LV2 UI of that kind): the parent then stays empty.
    pub fn editor_has_own_window(&self) -> bool {
        match &self.instance {
            FormatInstance::Lv2(plugin) => plugin.editor_has_own_window(),
            _ => false,
        }
    }

    /// Embeds the editor in `parent` and shows it; returns its size. An editor already
    /// open is closed first.
    ///
    /// # Errors
    ///
    /// The format's refusal to create, parent or size the editor:
    /// [`HostError::Unsupported`] without one, [`HostError::Refused`] or
    /// [`HostError::Status`] when a call fails, [`HostError::InvalidArgument`] for a
    /// window of a kind the editor can't be embedded in.
    pub fn open_editor(&mut self, parent: RawWindowHandle) -> Result<(u32, u32), HostError> {
        self.close_editor();
        match &mut self.instance {
            FormatInstance::Clap(plugin) => {
                plugin.create_gui(GuiApi::native(), false)?;
                plugin.set_gui_parent(parent)?;
                // Many editors refuse show/hide (they show once parented); not an error.
                let _ = plugin.show_gui();
                plugin.gui_size().ok_or(HostError::Refused("gui.get_size"))
            }
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.create_gui(parent),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(plugin) => {
                let editor = plugin.create_gui(parent)?;
                let size = whole(editor.size());
                self.au_editor = Some(editor);
                Ok(size)
            }
            FormatInstance::Lv2(plugin) => plugin.open_editor(parent),
        }
    }

    /// The open editor's size (pixels: physical on Windows and X11, logical on macOS).
    pub fn editor_size(&self) -> Option<(u32, u32)> {
        match &self.instance {
            FormatInstance::Clap(plugin) => plugin.gui_size(),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.gui_size(),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(_) => self.au_editor.as_ref().map(|editor| whole(editor.size())),
            FormatInstance::Lv2(plugin) => plugin.editor_size(),
        }
    }

    /// How the open editor resizes; `None` when it has one size. A format that only says
    /// whether it resizes resizes freely.
    pub fn editor_resize_hints(&self) -> Option<GuiResizeHints> {
        let free = GuiResizeHints {
            horizontal: true,
            vertical: true,
            aspect: None,
        };
        match &self.instance {
            FormatInstance::Clap(plugin) => plugin
                .can_resize_gui()
                .then(|| plugin.gui_resize_hints().unwrap_or(free)),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.can_resize_gui().then_some(free),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(_) => self
                .au_editor
                .as_ref()
                .and_then(crate::au::AuGui::resize_hints),
            FormatInstance::Lv2(plugin) => plugin.editor_resize_hints(),
        }
    }

    /// The nearest size to `width` × `height` the editor accepts (CLAP `adjust_size`, VST3
    /// `checkSizeConstraint`, an Audio Unit's or LV2 UI's fixed size); what was asked when
    /// it doesn't say.
    pub fn adjust_editor_size(&self, width: u32, height: u32) -> (u32, u32) {
        match &self.instance {
            FormatInstance::Clap(plugin) => plugin.adjust_gui_size(width, height),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.adjust_gui_size(width, height),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(_) => self
                .au_editor
                .as_ref()
                .map(|editor| editor.adjust_size(width, height)),
            FormatInstance::Lv2(plugin) => plugin.adjust_editor_size(width, height),
        }
        .unwrap_or((width, height))
    }

    /// Resizes the open editor (after the host resized its parent).
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] or [`HostError::Refused`] if the editor won't take the
    /// size; [`HostError::InvalidArgument`] if no CLAP editor is open. An Audio Unit's
    /// editor never fails.
    pub fn set_editor_size(&mut self, width: u32, height: u32) -> Result<(), HostError> {
        match &mut self.instance {
            FormatInstance::Clap(plugin) => plugin.set_gui_size(width, height),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.set_gui_size(width, height),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(_) => {
                if let Some(editor) = &self.au_editor {
                    editor.set_size(f64::from(width), f64::from(height));
                }
                Ok(())
            }
            FormatInstance::Lv2(plugin) => plugin.set_editor_size(width, height),
        }
    }

    /// Passes the host's display scale to the editor (CLAP `set_scale`, VST3
    /// `IPlugViewContentScaleSupport`, LV2 `ui:scaleFactor`); false when the format or the
    /// editor doesn't take one. An Audio Unit's view reads its window's backing scale
    /// itself.
    pub fn set_editor_scale(&mut self, scale: f64) -> bool {
        match &mut self.instance {
            FormatInstance::Clap(plugin) => plugin.set_gui_scale(scale),
            FormatInstance::Lv2(plugin) => plugin.set_editor_scale(scale),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.set_gui_scale(scale),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(_) => false,
        }
    }

    /// Closes the editor, if open (also done when the plugin is dropped).
    pub fn close_editor(&mut self) {
        match &mut self.instance {
            FormatInstance::Clap(plugin) => plugin.destroy_gui(),
            #[cfg(feature = "vst3")]
            FormatInstance::Vst3(plugin) => plugin.destroy_gui(),
            #[cfg(target_os = "macos")]
            FormatInstance::Au(_) => self.au_editor = None,
            FormatInstance::Lv2(plugin) => plugin.close_editor(),
        }
    }
}
