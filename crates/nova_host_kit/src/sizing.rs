//! Size maths for a hosting plugin's editor: a slim strip of the host's own (the chrome)
//! above the hosted plugin's editor.
//!
//! The rule is that the hosted editor is never stretched: the rack's window is the chrome
//! plus the editor's size; a resizable editor follows the window (through its own size
//! constraints), a fixed one stays its size and is centred (letterboxed) in whatever room
//! the DAW gives; anything bigger than the room scrolls. Sizes are in the editor's units
//! (points on macOS, pixels elsewhere) with the origin at the top left.

use serde::Serialize;

/// A width and height in the editor's units (points on macOS, pixels elsewhere).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Size {
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

impl Size {
    /// A size of `width` by `height`.
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    fn min(self, other: Self) -> Self {
        Self::new(self.width.min(other.width), self.height.min(other.height))
    }
}

/// The host's own strip above the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chrome {
    /// The strip's height.
    pub height: u32,
    /// The strip's controls need this much width; a narrower editor is centred under it.
    pub min_width: u32,
}

impl Chrome {
    /// The Dev Rack's strip.
    pub const DEFAULT: Self = Self {
        height: 36,
        min_width: 420,
    };
}

/// How the hosted editor resizes (CLAP `gui.get_resize_hints`, VST3 `canResize`, an AU
/// view's autoresizing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResizeHints {
    /// The width can change.
    pub horizontal: bool,
    /// The height can change.
    pub vertical: bool,
    /// `(width, height)` to keep, for editors that scale.
    pub aspect: Option<(u32, u32)>,
}

impl ResizeHints {
    /// One size only.
    pub const FIXED: Self = Self {
        horizontal: false,
        vertical: false,
        aspect: None,
    };

    /// Either side can change.
    pub fn is_resizable(&self) -> bool {
        self.horizontal || self.vertical
    }
}

/// The resize hints the rack gives its DAW: the editor's, without the aspect ratio (the
/// chrome makes the window's ratio differ from the editor's; a window that doesn't keep
/// it is letterboxed instead).
pub fn rack_hints(child: ResizeHints) -> ResizeHints {
    ResizeHints {
        aspect: None,
        ..child
    }
}

/// The window size for an editor of `child`'s size, at most `screen` (the visible area
/// the window may take, when known).
pub fn window_for(child: Size, chrome: Chrome, screen: Option<Size>) -> Size {
    let wanted = Size::new(
        child.width.max(chrome.min_width),
        child.height.saturating_add(chrome.height),
    );
    match screen {
        Some(screen) => wanted.min(screen),
        None => wanted,
    }
}

/// The room below the chrome in a window of `window`'s size.
pub fn area_in(window: Size, chrome: Chrome) -> Size {
    Size::new(window.width, window.height.saturating_sub(chrome.height))
}

/// The size a resizable editor is asked to take in `area`: the area, through its own
/// directions and aspect ratio (the caller then passes it through the editor's
/// `adjust_size`). A fixed editor keeps `current`.
pub fn child_target(area: Size, current: Size, hints: ResizeHints) -> Size {
    let mut target = Size::new(
        if hints.horizontal {
            area.width
        } else {
            current.width
        },
        if hints.vertical {
            area.height
        } else {
            current.height
        },
    );
    if let Some((aw, ah)) = hints.aspect.filter(|&(w, h)| w > 0 && h > 0) {
        // The largest size of that ratio inside the target.
        let by_width = u64::from(target.width) * u64::from(ah) / u64::from(aw);
        if by_width <= u64::from(target.height) {
            target.height = by_width as u32;
        } else {
            target.width = (u64::from(target.height) * u64::from(aw) / u64::from(ah)) as u32;
        }
    }
    target
}

/// Where the hosted editor goes in the area below the chrome.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    /// The room below the chrome.
    pub area: Size,
    /// The editor's size in the area (after any scaling to fit).
    pub child: Size,
    /// The editor's left edge in the area (centred where it is narrower).
    pub x: u32,
    /// The editor's top edge in the area (centred where it is shorter).
    pub y: u32,
    /// Wider than the area: the area scrolls horizontally.
    pub scroll_x: bool,
    /// Taller than the area: the area scrolls vertically.
    pub scroll_y: bool,
    /// The scale an editor that scales its contents is given to fit, when fitting by
    /// scaling was asked for and it is too big (1.0 otherwise).
    pub scale: f64,
}

/// Places an editor of `child`'s size in `area`: centred where smaller, scrolled where
/// bigger, never stretched.
pub fn place(area: Size, child: Size) -> Placement {
    Placement {
        area,
        child,
        x: area.width.saturating_sub(child.width) / 2,
        y: area.height.saturating_sub(child.height) / 2,
        scroll_x: child.width > area.width,
        scroll_y: child.height > area.height,
        scale: 1.0,
    }
}

/// As [`place`], but an editor that can scale its contents and is too big is scaled down
/// to fit (never up), keeping its proportions.
pub fn place_scaled(area: Size, child: Size) -> Placement {
    if child.width <= area.width && child.height <= area.height
        || child.width == 0
        || child.height == 0
    {
        return place(area, child);
    }
    let scale = (f64::from(area.width) / f64::from(child.width))
        .min(f64::from(area.height) / f64::from(child.height));
    let fitted = Size::new(
        (f64::from(child.width) * scale).floor() as u32,
        (f64::from(child.height) * scale).floor() as u32,
    );
    Placement {
        scale,
        ..place(area, fitted)
    }
}

/// The DAW gave the rack's window `window`: what to ask a resizable editor for, given its
/// current size and hints (`None` for a fixed one: it stays as it is).
pub fn on_window_resized(
    window: Size,
    chrome: Chrome,
    current: Size,
    hints: ResizeHints,
) -> Option<Size> {
    hints
        .is_resizable()
        .then(|| child_target(area_in(window, chrome), current, hints))
        .filter(|target| *target != current && target.width > 0 && target.height > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME: Chrome = Chrome {
        height: 36,
        min_width: 420,
    };

    #[test]
    fn the_window_is_the_chrome_plus_the_editor() {
        // A big editor and a tiny one (under the strip's width).
        assert_eq!(
            window_for(Size::new(1100, 760), CHROME, None),
            Size::new(1100, 796)
        );
        assert_eq!(
            window_for(Size::new(200, 120), CHROME, None),
            Size::new(420, 156)
        );
        // Too big for the screen: capped, the editor scrolls.
        let window = window_for(Size::new(3000, 2000), CHROME, Some(Size::new(1440, 860)));
        assert_eq!(window, Size::new(1440, 860));
        let placement = place(area_in(window, CHROME), Size::new(3000, 2000));
        assert!(placement.scroll_x && placement.scroll_y);
        assert_eq!((placement.x, placement.y), (0, 0));
    }

    #[test]
    fn a_small_or_fixed_editor_is_centred_never_stretched() {
        let placement = place(Size::new(420, 120), Size::new(200, 120));
        assert_eq!(
            (placement.x, placement.y, placement.child),
            (110, 0, Size::new(200, 120))
        );
        // The DAW forced a bigger window on a fixed editor: letterboxed.
        let window = Size::new(900, 700);
        assert_eq!(
            on_window_resized(window, CHROME, Size::new(400, 300), ResizeHints::FIXED),
            None
        );
        let placement = place(area_in(window, CHROME), Size::new(400, 300));
        assert_eq!((placement.x, placement.y), (250, 182));
        assert!(!placement.scroll_x && !placement.scroll_y);
    }

    #[test]
    fn a_resizable_editor_follows_the_window_in_its_directions() {
        let both = ResizeHints {
            horizontal: true,
            vertical: true,
            aspect: None,
        };
        assert_eq!(
            on_window_resized(Size::new(1000, 636), CHROME, Size::new(800, 500), both),
            Some(Size::new(1000, 600))
        );
        let wide_only = ResizeHints {
            vertical: false,
            ..both
        };
        assert_eq!(
            on_window_resized(Size::new(1000, 636), CHROME, Size::new(800, 500), wide_only),
            Some(Size::new(1000, 500))
        );
        // Nothing to do when it already fits.
        assert_eq!(
            on_window_resized(Size::new(800, 536), CHROME, Size::new(800, 500), both),
            None
        );
    }

    #[test]
    fn an_aspect_ratio_is_kept_and_the_rest_letterboxed() {
        let hints = ResizeHints {
            horizontal: true,
            vertical: true,
            aspect: Some((4, 3)),
        };
        let target = child_target(Size::new(1000, 600), Size::new(400, 300), hints);
        assert_eq!(target, Size::new(800, 600));
        let placement = place(Size::new(1000, 600), target);
        assert_eq!((placement.x, placement.y), (100, 0));
        assert_eq!(rack_hints(hints).aspect, None);
        assert!(rack_hints(hints).is_resizable());
    }

    #[test]
    fn scaling_to_fit_only_shrinks() {
        let placement = place_scaled(Size::new(1000, 500), Size::new(2000, 800));
        assert!((placement.scale - 0.5).abs() < 1e-9);
        assert_eq!(placement.child, Size::new(1000, 400));
        assert_eq!(placement.y, 50);
        assert_eq!(
            place_scaled(Size::new(1000, 500), Size::new(500, 400)).scale,
            1.0
        );
    }
}
