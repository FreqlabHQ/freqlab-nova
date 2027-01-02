//! The Linux window's arithmetic, apart from X11 so it is tested on every system: the
//! desktop's scale, where a saved window goes back, the editor's size under the menu bar,
//! and which keys the menus and shortcuts take.

#![cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "Linux's; compiled elsewhere for its tests")
)]

use nova_plugin_api::GuiSize;

use crate::drawn_menu::{MenuKey, Rect};
use crate::menu_bar::Shortcut;
use crate::settings::WindowFrame;

/// The scales the menus are drawn at.
const SCALES: std::ops::RangeInclusive<f64> = 1.0..=4.0;

/// The desktop's scale: `Xft.dpi` over 96 from the X resources (`xrdb -query`), as the
/// editor reads it; 1 without one.
pub(crate) fn desktop_scale(resources: Option<&str>) -> f64 {
    resources
        .into_iter()
        .flat_map(str::lines)
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim() == "Xft.dpi")
        .and_then(|(_, value)| value.trim().parse::<f64>().ok())
        .filter(|dpi| dpi.is_finite() && *dpi > 0.0)
        .map_or(1.0, |dpi| {
            (dpi / 96.0).clamp(*SCALES.start(), *SCALES.end())
        })
}

/// How much of a window must be on the screen for it to go back where it was.
const ON_SCREEN: i32 = 48;

/// Where a window saved at `saved` goes back to on `screen`: its place, while enough of
/// its top is on the screen to move it by; else `None`, for the window manager to place.
pub(crate) fn restored_position(saved: Option<WindowFrame>, screen: Rect) -> Option<(i32, i32)> {
    let saved = saved?;
    let (x, y) = (saved.x.round() as i32, saved.y.round() as i32);
    let width = saved.width.round() as i32;
    let visible = x + width >= screen.x + ON_SCREEN
        && x <= screen.x + screen.width - ON_SCREEN
        && y >= screen.y
        && y <= screen.y + screen.height - ON_SCREEN;
    visible.then_some((x, y))
}

/// The editor's size in a window `width` × `height` with the menu bar at its top.
pub(crate) fn content_size(width: i32, height: i32, bar_height: i32) -> GuiSize {
    GuiSize {
        width: width.max(1) as u32,
        height: (height - bar_height).max(1) as u32,
    }
}

/// The editor's size to ask the window for when the window manager made it `size` and the
/// editor took `taken`; `None` when they agree, or when the window manager kept the window
/// at `size` already once after being asked (`refused`): asked again, a tiling window
/// manager and the window would go back and forth.
pub(crate) fn snap_to(
    size: GuiSize,
    taken: Option<GuiSize>,
    refused: Option<GuiSize>,
) -> Option<GuiSize> {
    taken.filter(|&taken| taken != size && refused != Some(size))
}

/// Keysyms (`X11/keysymdef.h`).
mod keysym {
    pub(super) const ESCAPE: u64 = 0xff1b;
    pub(super) const RETURN: u64 = 0xff0d;
    pub(super) const KP_ENTER: u64 = 0xff8d;
    pub(super) const SPACE: u64 = 0x20;
    pub(super) const LEFT: u64 = 0xff51;
    pub(super) const UP: u64 = 0xff52;
    pub(super) const RIGHT: u64 = 0xff53;
    pub(super) const DOWN: u64 = 0xff54;
    pub(super) const F10: u64 = 0xffc7;
}

/// `ShiftMask` and `ControlMask` in a key event's state.
const SHIFT: u32 = 0x01;
const CONTROL: u32 = 0x04;

/// The menu key `keysym` is, for open menus.
pub(crate) fn menu_key(keysym: u64) -> Option<MenuKey> {
    Some(match keysym {
        keysym::UP => MenuKey::Up,
        keysym::DOWN => MenuKey::Down,
        keysym::LEFT => MenuKey::Left,
        keysym::RIGHT => MenuKey::Right,
        keysym::RETURN | keysym::KP_ENTER | keysym::SPACE => MenuKey::Enter,
        keysym::ESCAPE => MenuKey::Escape,
        _ => return None,
    })
}

/// Whether `keysym` opens the menu bar from the keyboard (F10).
pub(crate) fn opens_menus(keysym: u64, state: u32) -> bool {
    keysym == keysym::F10 && state & (SHIFT | CONTROL) == 0
}

/// The shortcut a letter with Ctrl held is; `None` without Ctrl.
pub(crate) fn shortcut(keysym: u64, state: u32) -> Option<Shortcut> {
    if state & CONTROL == 0 {
        return None;
    }
    let key = char::from_u32(u32::try_from(keysym).ok()?)?;
    key.is_ascii_alphabetic().then(|| Shortcut {
        key: key.to_ascii_lowercase(),
        shift: state & SHIFT != 0,
    })
}

/// The keysym of a shortcut's letter, for the key grabs.
pub(crate) fn shortcut_keysym(shortcut: Shortcut) -> u64 {
    u64::from(shortcut.key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_is_xft_dpi_over_96() {
        assert_eq!(
            desktop_scale(Some("Xcursor.size:\t24\nXft.dpi:\t192\n")),
            2.0
        );
        assert_eq!(desktop_scale(Some("Xft.dpi: 144")), 1.5);
        assert_eq!(desktop_scale(Some("Xft.dpi:\t72")), 1.0);
        assert_eq!(desktop_scale(Some("Xft.antialias: 1")), 1.0);
        assert_eq!(desktop_scale(Some("Xft.dpi: lots")), 1.0);
        assert_eq!(desktop_scale(None), 1.0);
    }

    #[test]
    fn a_window_goes_back_only_where_it_can_be_moved_from() {
        let screen = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let frame = |x: f64, y: f64| WindowFrame {
            x,
            y,
            width: 800.0,
            height: 600.0,
        };
        assert_eq!(
            restored_position(Some(frame(100.0, 80.0)), screen),
            Some((100, 80))
        );
        // Partly off the left, with its right part still there.
        assert_eq!(
            restored_position(Some(frame(-700.0, 80.0)), screen),
            Some((-700, 80))
        );
        // On a screen that has gone.
        assert_eq!(restored_position(Some(frame(2500.0, 80.0)), screen), None);
        assert_eq!(restored_position(Some(frame(100.0, 1070.0)), screen), None);
        assert_eq!(restored_position(Some(frame(100.0, -30.0)), screen), None);
        assert_eq!(restored_position(None, screen), None);
    }

    #[test]
    fn the_editor_has_the_window_below_the_bar() {
        assert_eq!(
            content_size(800, 626, 26),
            GuiSize {
                width: 800,
                height: 600
            }
        );
        assert_eq!(
            content_size(0, 10, 26),
            GuiSize {
                width: 1,
                height: 1
            }
        );
    }

    #[test]
    fn the_window_snaps_to_the_editor_once_per_size_the_window_manager_keeps() {
        let size = |width, height| GuiSize { width, height };
        let (kept, editor) = (size(300, 200), size(640, 400));
        assert_eq!(snap_to(kept, Some(editor), None), Some(editor));
        // The window manager kept it there after the window asked: left alone.
        assert_eq!(snap_to(kept, Some(editor), Some(kept)), None);
        // Another size the user makes is snapped again.
        assert_eq!(
            snap_to(size(500, 300), Some(editor), Some(kept)),
            Some(editor)
        );
        assert_eq!(snap_to(editor, Some(editor), None), None);
        assert_eq!(snap_to(kept, None, None), None);
    }

    #[test]
    fn keys_map_to_menu_keys_and_shortcuts() {
        assert_eq!(menu_key(0xff54), Some(MenuKey::Down));
        assert_eq!(menu_key(0xff0d), Some(MenuKey::Enter));
        assert_eq!(menu_key(0x61), None);
        assert!(opens_menus(0xffc7, 0));
        assert!(!opens_menus(0xffc7, CONTROL));
        assert_eq!(
            shortcut(u64::from(b'o'), CONTROL),
            Some(Shortcut {
                key: 'o',
                shift: false
            })
        );
        // With Shift the keysym may be the capital.
        assert_eq!(
            shortcut(u64::from(b'S'), CONTROL | SHIFT),
            Some(Shortcut {
                key: 's',
                shift: true
            })
        );
        assert_eq!(shortcut(u64::from(b'o'), 0), None);
        assert_eq!(shortcut(0xff0d, CONTROL), None);
    }
}
