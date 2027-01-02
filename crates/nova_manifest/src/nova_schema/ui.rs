//! plugin.toml's `[ui]` section: the editor's stack, size, layout and keyboard mode.

use serde::Deserialize;

use super::default_true;
use crate::{Result, invalid};

/// plugin.toml `[ui] option`: what the editor is made with. Default `"r3f-hybrid"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum UiOption {
    /// `"dom"`: a React DOM page, no 3D.
    Dom,
    /// `"r3f-hybrid"`, the default: a DOM page with a 3D canvas in it.
    #[default]
    R3fHybrid,
    /// `"r3f-full"`: the whole editor is one 3D scene.
    R3fFull,
    /// The plugin's own native editor (`Dsp::editor`, nova_plugin's `native-editor`
    /// feature): no src-gui and no WebView.
    Native,
    /// No editor: the host shows its own generic controls (utilities, test plugins).
    None,
}

impl UiOption {
    /// Whether the editor is a web page (src-gui, run in the WebView).
    pub fn is_web(self) -> bool {
        matches!(self, Self::Dom | Self::R3fHybrid | Self::R3fFull)
    }

    /// The plugin.toml spelling: `"dom"`, `"r3f-hybrid"`, `"r3f-full"`, `"native"` or `"none"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dom => "dom",
            Self::R3fHybrid => "r3f-hybrid",
            Self::R3fFull => "r3f-full",
            Self::Native => "native",
            Self::None => "none",
        }
    }
}

/// Where an editor's key presses go by default (the user can change it per instance).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum UiKeyboard {
    /// Keys go to the host (transport, computer-keyboard MIDI, shortcuts) unless the page
    /// claims them: text fields, `useKeyCapture`, a keyboard-focused control's own keys.
    #[default]
    Host,
    /// The page keeps every key while it has focus, except Space (the host's transport).
    Editor,
    /// Every key goes to the page, and a script hands focus back to the host after each
    /// gesture.
    Js,
}

impl UiKeyboard {
    /// The plugin.toml spelling: `"host"`, `"editor"` or `"js"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Editor => "editor",
            Self::Js => "js",
        }
    }
}

/// How an editor adapts to its window size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum UiLayout {
    /// The layout adapts: controls wrap, grow and shrink (CSS layout).
    #[default]
    Reflow,
    /// A fixed design (`size`) scaled uniformly to the window, as image-based designs
    /// need. Keeps `size`'s aspect ratio unless `keep_aspect_ratio = false`.
    Scale,
}

impl UiLayout {
    /// The plugin.toml spelling: `"reflow"` or `"scale"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reflow => "reflow",
            Self::Scale => "scale",
        }
    }
}

/// plugin.toml `[ui]`: the editor's stack, window size, resizing and network access. Sizes are
/// `[width, height]` in logical (CSS) pixels.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiSection {
    /// `option`: the editor's stack, or `"none"` for the host's generic controls. Default
    /// `"r3f-hybrid"`.
    #[serde(default)]
    pub option: UiOption,
    /// Default editor size in logical pixels.
    #[serde(default = "default_size")]
    pub size: [u32; 2],
    /// `min_size`: the smallest size when resizing, at most `size` each way. `None`: `size`
    /// ([`UiSection::min_size`]).
    #[serde(default)]
    pub min_size: Option<[u32; 2]>,
    /// `max_size`: the largest size when resizing, at least `size` each way. `None`:
    /// [`DEFAULT_UI_MAX_SIZE`], or `size` where larger ([`UiSection::max_size`]).
    #[serde(default)]
    pub max_size: Option<[u32; 2]>,
    /// `resizable`: whether the user may resize the editor. Default true.
    #[serde(default = "default_true")]
    pub resizable: bool,
    /// How the editor adapts to its window: `reflow` (default) or `scale`.
    #[serde(default)]
    pub layout: UiLayout,
    /// Where key presses go by default: `host` (default), `editor` or `js`.
    #[serde(default)]
    pub keyboard: UiKeyboard,
    /// Keep the width:height ratio of `size` while resizing. Unset: on for `layout =
    /// "scale"`, off otherwise (see [`UiSection::keeps_aspect_ratio`]).
    #[serde(default)]
    pub keep_aspect_ratio: Option<bool>,
    /// Origins the page may fetch from or navigate to, in addition to its own bundle.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Network access the editor opts into (off by default: the editor is offline).
    #[serde(default)]
    pub network: UiNetwork,
    /// The editor's background colour (`"#rrggbb"`), painted before the page has drawn,
    /// so the editor doesn't flash white as it opens. Match the UI's own background.
    #[serde(default)]
    pub background: Option<String>,
    /// `keep_alive`: when the host closes the web editor, keep its page running, hidden,
    /// so it reopens at once with its state. It holds the page's memory for the plugin's
    /// life. Default false. macOS only; elsewhere the editor closes as usual.
    #[serde(default)]
    pub keep_alive: bool,
}

/// `[ui] network`: the origins an editor may reach. Using it means the plugin's editor
/// makes network calls; the Content-Security-Policy is widened to exactly these origins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiNetwork {
    /// Origins the page may `fetch`, open WebSockets to or navigate to (`connect-src`).
    #[serde(default)]
    pub connect: Vec<String>,
    /// Origins the page may load images from (`img-src`).
    #[serde(default)]
    pub images: Vec<String>,
}

/// The largest editor size when plugin.toml sets no `max_size` (or `size`, if larger).
pub const DEFAULT_UI_MAX_SIZE: [u32; 2] = [2400, 1600];

impl UiSection {
    /// The smallest editor size: `min_size`, else `size`.
    pub fn min_size(&self) -> [u32; 2] {
        self.min_size.unwrap_or(self.size)
    }

    /// The largest editor size: `max_size`, or [`DEFAULT_UI_MAX_SIZE`] grown to fit `size`.
    pub fn max_size(&self) -> [u32; 2] {
        self.max_size.unwrap_or([
            self.size[0].max(DEFAULT_UI_MAX_SIZE[0]),
            self.size[1].max(DEFAULT_UI_MAX_SIZE[1]),
        ])
    }

    /// Whether resizing keeps `size`'s width:height: `keep_aspect_ratio`, or by default
    /// whether the design scales (`layout = "scale"`).
    pub fn keeps_aspect_ratio(&self) -> bool {
        self.keep_aspect_ratio
            .unwrap_or(self.layout == UiLayout::Scale)
    }

    /// Whether a web editor declares origins beyond its own bundle (`allowed_origins`,
    /// `network.connect` or `network.images`), so it reaches the network. Other editors
    /// don't read these keys.
    pub fn reaches_network(&self) -> bool {
        self.option.is_web()
            && !(self.allowed_origins.is_empty()
                && self.network.connect.is_empty()
                && self.network.images.is_empty())
    }

    /// Every origin the page may connect to: `allowed_origins` and `network.connect`.
    pub fn connect_origins(&self) -> Vec<String> {
        let mut origins = self.allowed_origins.clone();
        for origin in &self.network.connect {
            if !origins.contains(origin) {
                origins.push(origin.clone());
            }
        }
        origins
    }

    /// `background` as RGB, if set.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`](crate::Error::Invalid) when `background` is set but isn't `#`
    /// followed by six hex digits.
    pub fn background_rgb(&self) -> Result<Option<(u8, u8, u8)>> {
        let Some(text) = &self.background else {
            return Ok(None);
        };
        let hex = text
            .strip_prefix('#')
            .filter(|hex| hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()));
        let Some(hex) = hex else {
            return Err(invalid(
                "ui.background",
                format_args!("{text:?} isn't a \"#rrggbb\" colour"),
            ));
        };
        let byte = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).unwrap_or(0);
        Ok(Some((byte(0), byte(2), byte(4))))
    }
}

impl Default for UiSection {
    fn default() -> Self {
        Self {
            option: UiOption::default(),
            size: default_size(),
            min_size: None,
            max_size: None,
            resizable: true,
            layout: UiLayout::default(),
            keyboard: UiKeyboard::default(),
            keep_aspect_ratio: None,
            allowed_origins: Vec::new(),
            network: UiNetwork::default(),
            background: None,
            keep_alive: false,
        }
    }
}

fn default_size() -> [u32; 2] {
    [720, 480]
}
