//! Where the editor's keys go (the plugin's `KeyboardRouting`), applied on X11.
//!
//! X11 sends keys to the window with the input focus, and a host keeps it on its own
//! window when the editor is clicked: hosts embed plugin windows by id and send no XEmbed
//! focus messages. That is host mode's behaviour already (every key to the host). While the
//! routing wants keys in the page (a text field has focus, or the user gave the editor the
//! keyboard) the helper takes the focus, and gives it back when that ends; keys the routing
//! sends to the host meanwhile are re-sent to the window that had the focus. A chord the
//! page claims while the host has the focus can't be taken from it: on Linux claimed chords
//! work only while the editor has the keyboard.

use std::collections::HashMap;

use gtk::gdk;
use nova_webview::{
    AcceleratorDestination, KeyEventDestination, KeyboardKey, KeyboardModifiers, KeyboardRouting,
};

/// Where one key goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    Page,
    Host,
    Both,
}

impl Route {
    pub(crate) fn to_page(self) -> bool {
        matches!(self, Self::Page | Self::Both)
    }

    pub(crate) fn to_host(self) -> bool {
        matches!(self, Self::Host | Self::Both)
    }
}

/// The routing in force, and where each held key's press went (its release follows it).
pub(crate) struct Keys {
    routing: KeyboardRouting,
    held: HashMap<u16, Route>,
}

impl Keys {
    pub(crate) fn new(routing: KeyboardRouting) -> Self {
        Self {
            routing,
            held: HashMap::new(),
        }
    }

    pub(crate) fn set_routing(&mut self, routing: KeyboardRouting) {
        self.routing = routing;
    }

    /// Whether the page wants keys now (its default destination includes it), so the
    /// editor should have the keyboard focus.
    pub(crate) fn page_wants_keys(&self) -> bool {
        self.routing.key_event_default() != KeyEventDestination::Parent
    }

    /// Where a key event goes. A release goes where its press went.
    pub(crate) fn route(&mut self, event: &gdk::EventKey) -> Route {
        let code = event.hardware_keycode();
        if event.event_type() == gdk::EventType::KeyRelease {
            return self.held.remove(&code).unwrap_or(Route::Page);
        }
        let route = route(&self.routing, *event.keyval(), event.state());
        self.held.insert(code, route);
        route
    }
}

/// Where a key with `keyval` and `state` goes under `routing`. Keys with Control, Alt or
/// Super held are accelerators.
pub(crate) fn route(routing: &KeyboardRouting, keyval: u32, state: gdk::ModifierType) -> Route {
    let held = held(state);
    let accelerator = state.intersects(
        gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::MOD1_MASK
            | gdk::ModifierType::SUPER_MASK,
    );
    let Some(key) = key(keyval) else {
        // A key the routing can't name follows the default.
        return if accelerator {
            from_accelerator(routing.accelerator_default())
        } else {
            from_key_event(routing.key_event_default())
        };
    };
    if accelerator {
        from_accelerator(routing.accelerator_destination(key, held))
    } else {
        from_key_event(routing.key_event_destination(key, held))
    }
}

fn held(state: gdk::ModifierType) -> KeyboardModifiers {
    KeyboardModifiers::held(
        state.contains(gdk::ModifierType::SHIFT_MASK),
        state.contains(gdk::ModifierType::CONTROL_MASK),
        state.contains(gdk::ModifierType::MOD1_MASK),
        state.contains(gdk::ModifierType::SUPER_MASK),
    )
}

fn from_key_event(destination: KeyEventDestination) -> Route {
    match destination {
        KeyEventDestination::WebView => Route::Page,
        KeyEventDestination::Parent => Route::Host,
        KeyEventDestination::WebViewAndParent => Route::Both,
    }
}

fn from_accelerator(destination: AcceleratorDestination) -> Route {
    match destination {
        AcceleratorDestination::WebView(_) => Route::Page,
        AcceleratorDestination::Parent => Route::Host,
        AcceleratorDestination::WebViewAndParent(_) => Route::Both,
    }
}

/// The routing's name for an X keysym, if it has one.
fn key(keyval: u32) -> Option<KeyboardKey> {
    const LETTERS: [KeyboardKey; 26] = [
        KeyboardKey::A,
        KeyboardKey::B,
        KeyboardKey::C,
        KeyboardKey::D,
        KeyboardKey::E,
        KeyboardKey::F,
        KeyboardKey::G,
        KeyboardKey::H,
        KeyboardKey::I,
        KeyboardKey::J,
        KeyboardKey::K,
        KeyboardKey::L,
        KeyboardKey::M,
        KeyboardKey::N,
        KeyboardKey::O,
        KeyboardKey::P,
        KeyboardKey::Q,
        KeyboardKey::R,
        KeyboardKey::S,
        KeyboardKey::T,
        KeyboardKey::U,
        KeyboardKey::V,
        KeyboardKey::W,
        KeyboardKey::X,
        KeyboardKey::Y,
        KeyboardKey::Z,
    ];
    // Keysyms from X11's keysymdef.h.
    Some(match keyval {
        0x61..=0x7a => LETTERS[(keyval - 0x61) as usize],
        0x41..=0x5a => LETTERS[(keyval - 0x41) as usize],
        0x20 => KeyboardKey::Space,
        0xff1b => KeyboardKey::Escape,
        0xff0d | 0xff8d => KeyboardKey::Enter,
        0xff09 | 0xfe20 => KeyboardKey::Tab,
        0xff08 => KeyboardKey::Backspace,
        0xffff => KeyboardKey::Delete,
        0xff51 => KeyboardKey::ArrowLeft,
        0xff52 => KeyboardKey::ArrowUp,
        0xff53 => KeyboardKey::ArrowRight,
        0xff54 => KeyboardKey::ArrowDown,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use nova_webview::{KeyboardChord, WebViewAcceleratorDelivery};

    use super::*;

    fn host_mode_claiming_space() -> KeyboardRouting {
        KeyboardRouting::new(KeyEventDestination::Parent, AcceleratorDestination::Parent)
            .route_key_event(
                KeyboardChord::new(KeyboardKey::Space),
                KeyEventDestination::WebView,
            )
            .route_accelerator(
                KeyboardChord::new(KeyboardKey::Z).with_primary_modifier(),
                AcceleratorDestination::WebView(WebViewAcceleratorDelivery::KeyEvent),
            )
    }

    #[test]
    fn host_mode_sends_keys_to_the_host_but_the_claimed_ones() {
        let routing = host_mode_claiming_space();
        let none = gdk::ModifierType::empty();
        assert_eq!(route(&routing, 0x20, none), Route::Page);
        assert_eq!(route(&routing, 0x61, none), Route::Host, "a");
        assert_eq!(
            route(&routing, 0xffbe, none),
            Route::Host,
            "F1 follows the default"
        );
        assert_eq!(
            route(&routing, 0x7a, gdk::ModifierType::CONTROL_MASK),
            Route::Page,
            "Ctrl+Z was claimed"
        );
        assert_eq!(
            route(&routing, 0x79, gdk::ModifierType::CONTROL_MASK),
            Route::Host
        );
    }

    #[test]
    fn letters_name_the_same_key_in_either_case() {
        assert_eq!(key(0x61), Some(KeyboardKey::A));
        assert_eq!(key(0x5a), Some(KeyboardKey::Z));
        assert_eq!(key(0xff0d), Some(KeyboardKey::Enter));
        assert_eq!(key(0xffbe), None);
    }
}
