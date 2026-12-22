//! Where the editor's key presses go: to the host (transport, computer-keyboard MIDI, its
//! shortcuts) or to the page.
//!
//! A WebView takes keyboard focus as soon as it's clicked, and WebKit only hands an unused
//! key back to the host asynchronously and never its key-up, so Space misses the transport
//! and computer-keyboard notes hang. [`KeyboardMode::Host`] fixes that natively: the
//! WebView forwards each key to the host before WebKit or WebView2 sees it, except while
//! the page needs keys (a text field or a `data-nova-keys` element has focus) or for the
//! chords the page claimed: `useKeyCapture`, and a control's own keys while it has
//! keyboard focus. "Editor keys" (the user's toggle, or `editor` mode) give the page every
//! key but Space, the way a native editor with keyboard focus works.
//!
//! Precedence, first match wins: a focused text field (every key to the page), editor keys
//! or `editor` mode (every key but an unclaimed Space), `js` mode (every key), then host
//! mode with the claimed chords.

use nova_webview_editor::nova_webview::{
    AcceleratorDestination, KeyEventDestination, KeyboardChord, KeyboardKey, KeyboardRouting,
    WebViewAcceleratorDelivery,
};

/// How the editor shares the keyboard with the host, a per-instance setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyboardMode {
    /// Every key goes to the host natively, unless the page claimed it (default).
    Host,
    /// The page gets every key but an unmodified Space, which still starts the host's
    /// transport unless the page claimed it. Tab walks the editor's controls.
    Editor,
    /// The page gets every key; the frontend runtime gives focus back to the host after
    /// each gesture and drops a stray Space.
    Js,
}

impl KeyboardMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Editor => "editor",
            Self::Js => "js",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "host" => Some(Self::Host),
            // `native-space` is the older name, still read from saved sessions.
            "editor" | "native-space" => Some(Self::Editor),
            "js" => Some(Self::Js),
            _ => None,
        }
    }
}

/// The native routing for a mode. `page_wants_keys` is true while a text field (or an
/// element marked `data-nova-keys`) has focus; `editor_keys` while the user has handed the
/// keyboard to the editor (until Escape or focus leaves it); `claimed` are the chords the
/// page took (`useKeyCapture`, a keyboard-focused control's keys).
pub(crate) fn keyboard_routing(
    mode: KeyboardMode,
    page_wants_keys: bool,
    editor_keys: bool,
    claimed: &[KeyboardChord],
) -> KeyboardRouting {
    let to_page = KeyboardRouting::new(
        KeyEventDestination::WebView,
        AcceleratorDestination::WebView(WebViewAcceleratorDelivery::PlatformDefault),
    );
    if page_wants_keys {
        return to_page;
    }
    let mode = if editor_keys && mode == KeyboardMode::Host {
        KeyboardMode::Editor
    } else {
        mode
    };
    match mode {
        KeyboardMode::Js => to_page,
        KeyboardMode::Editor => {
            let space = KeyboardChord::new(KeyboardKey::Space);
            if claimed.contains(&space) {
                to_page
            } else {
                to_page.route_key_event(space, KeyEventDestination::Parent)
            }
        }
        KeyboardMode::Host => claimed.iter().fold(
            KeyboardRouting::new(KeyEventDestination::Parent, AcceleratorDestination::Parent),
            |routing, chord| {
                // A claimed chord reaches the page as a DOM key event, whichever path the
                // platform delivers it on (Command chords come through performKeyEquivalent
                // on macOS, Ctrl and non-text keys as accelerators on Windows).
                routing
                    .route_key_event(*chord, KeyEventDestination::WebView)
                    .route_accelerator(
                        *chord,
                        AcceleratorDestination::WebView(WebViewAcceleratorDelivery::KeyEvent),
                    )
            },
        ),
    }
}

/// Parses a `useKeyCapture` chord ("Space", "Shift+Delete", "Mod+Z", "KeyA", "Digit1"), in
/// the same notation as nova-react's `matchesChord`. `None` for a key the native routing
/// can't name (it then stays with the host in host mode).
pub(crate) fn parse_chord(chord: &str) -> Option<KeyboardChord> {
    let mut parts: Vec<String> = chord
        .split('+')
        .map(|part| part.trim().to_ascii_lowercase())
        .collect();
    let key = parts.pop()?;
    let mut parsed = KeyboardChord::new(parse_key(&key)?);
    for modifier in parts {
        parsed = match modifier.as_str() {
            "shift" => parsed.with_shift(),
            "alt" | "option" => parsed.with_alt(),
            "ctrl" | "control" => parsed.with_control(),
            "meta" | "cmd" | "command" => parsed.with_command(),
            "mod" | "primary" => parsed.with_primary_modifier(),
            _ => return None,
        };
    }
    Some(parsed)
}

fn parse_key(key: &str) -> Option<KeyboardKey> {
    let key = key
        .strip_prefix("key")
        .filter(|rest| rest.len() == 1)
        .or_else(|| key.strip_prefix("digit"))
        .unwrap_or(key);
    let named = match key {
        "space" | " " => KeyboardKey::Space,
        "escape" | "esc" => KeyboardKey::Escape,
        "enter" | "return" => KeyboardKey::Enter,
        "tab" => KeyboardKey::Tab,
        "backspace" => KeyboardKey::Backspace,
        "delete" | "del" => KeyboardKey::Delete,
        "arrowleft" | "left" => KeyboardKey::ArrowLeft,
        "arrowright" | "right" => KeyboardKey::ArrowRight,
        "arrowup" | "up" => KeyboardKey::ArrowUp,
        "arrowdown" | "down" => KeyboardKey::ArrowDown,
        // macOS kVK_Home, kVK_End, kVK_PageUp, kVK_PageDown; Windows VK_HOME, VK_END,
        // VK_PRIOR, VK_NEXT.
        "home" => KeyboardKey::native(Some(0x73), Some(0x24)),
        "end" => KeyboardKey::native(Some(0x77), Some(0x23)),
        "pageup" => KeyboardKey::native(Some(0x74), Some(0x21)),
        "pagedown" => KeyboardKey::native(Some(0x79), Some(0x22)),
        _ => {
            let mut chars = key.chars();
            let (Some(character), None) = (chars.next(), chars.next()) else {
                return None;
            };
            return letter(character).or_else(|| digit(character));
        }
    };
    Some(named)
}

fn letter(character: char) -> Option<KeyboardKey> {
    use KeyboardKey::*;
    const LETTERS: [KeyboardKey; 26] = [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ];
    character
        .is_ascii_lowercase()
        .then(|| LETTERS[(character as u8 - b'a') as usize])
}

/// The top-row digits: macOS ANSI key codes (kVK_ANSI_0..9 aren't in order) and Windows
/// virtual keys 0x30..0x39.
fn digit(character: char) -> Option<KeyboardKey> {
    const MACOS: [u16; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
    let value = character.to_digit(10)? as usize;
    Some(KeyboardKey::native(
        Some(MACOS[value]),
        Some(0x30 + value as u32),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn space() -> KeyboardChord {
        KeyboardChord::new(KeyboardKey::Space)
    }

    #[test]
    fn host_mode_sends_every_key_to_the_host() {
        let routing = keyboard_routing(KeyboardMode::Host, false, false, &[]);
        assert_eq!(routing.key_event_default(), KeyEventDestination::Parent);
        assert_eq!(
            routing.accelerator_default(),
            AcceleratorDestination::Parent
        );
        assert!(routing.key_event_rules().is_empty());
    }

    #[test]
    fn a_focused_text_field_keeps_every_key_in_the_page() {
        for mode in [KeyboardMode::Host, KeyboardMode::Editor, KeyboardMode::Js] {
            let routing = keyboard_routing(mode, true, false, &[space()]);
            assert_eq!(routing.key_event_default(), KeyEventDestination::WebView);
            assert_eq!(
                routing.accelerator_default(),
                AcceleratorDestination::WebView(WebViewAcceleratorDelivery::PlatformDefault),
                "copy, paste and undo work in the field"
            );
            assert!(routing.key_event_rules().is_empty());
        }
    }

    #[test]
    fn claimed_chords_reach_the_page_in_host_mode() {
        let undo = parse_chord("Mod+Z").unwrap();
        let routing = keyboard_routing(KeyboardMode::Host, false, false, &[space(), undo]);
        assert_eq!(routing.key_event_default(), KeyEventDestination::Parent);
        let rules = routing.key_event_rules();
        assert_eq!(rules.len(), 2);
        assert!(
            rules
                .iter()
                .all(|rule| rule.destination == KeyEventDestination::WebView)
        );
        assert_eq!(rules[0].chord, space());
        assert_eq!(
            routing.accelerator_rules()[1].destination,
            AcceleratorDestination::WebView(WebViewAcceleratorDelivery::KeyEvent)
        );
    }

    #[test]
    fn js_and_editor_modes_keep_their_routing() {
        let js = keyboard_routing(KeyboardMode::Js, false, false, &[]);
        assert_eq!(js.key_event_default(), KeyEventDestination::WebView);
        assert!(js.key_event_rules().is_empty());

        let native = keyboard_routing(KeyboardMode::Editor, false, false, &[]);
        assert_eq!(native.key_event_default(), KeyEventDestination::WebView);
        assert_eq!(native.key_event_rules().len(), 1);
        assert_eq!(native.key_event_rules()[0].chord, space());
        assert_eq!(
            native.key_event_rules()[0].destination,
            KeyEventDestination::Parent
        );
        assert!(
            keyboard_routing(KeyboardMode::Editor, false, false, &[space()])
                .key_event_rules()
                .is_empty(),
            "a UI that claimed Space keeps it"
        );
    }

    #[test]
    fn modes_round_trip_through_their_names() {
        for mode in [KeyboardMode::Host, KeyboardMode::Editor, KeyboardMode::Js] {
            assert_eq!(KeyboardMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(KeyboardMode::parse("native"), None);
        assert_eq!(
            KeyboardMode::parse("native-space"),
            Some(KeyboardMode::Editor),
            "the old name still loads"
        );
    }

    #[test]
    fn editor_keys_route_like_editor_mode_until_turned_off() {
        let undo = parse_chord("Mod+Z").unwrap();
        let handed = keyboard_routing(KeyboardMode::Host, false, true, &[undo]);
        assert_eq!(handed.key_event_default(), KeyEventDestination::WebView);
        assert_eq!(
            handed.key_event_rules().len(),
            1,
            "Space still reaches the host"
        );
        assert_eq!(handed.key_event_rules()[0].chord, space());
        assert_eq!(
            handed.key_event_rules()[0].destination,
            KeyEventDestination::Parent
        );
        // Off again: host mode with its claims.
        let back = keyboard_routing(KeyboardMode::Host, false, false, &[undo]);
        assert_eq!(back.key_event_default(), KeyEventDestination::Parent);
        // A text field still gets every key, Space included.
        let typing = keyboard_routing(KeyboardMode::Host, true, true, &[]);
        assert!(typing.key_event_rules().is_empty());
        assert_eq!(typing.key_event_default(), KeyEventDestination::WebView);
    }

    #[test]
    fn a_keyboard_focused_controls_keys_reach_the_page_in_host_mode() {
        let arrows: Vec<_> = ["ArrowUp", "ArrowDown", "Home", "End"]
            .iter()
            .filter_map(|chord| parse_chord(chord))
            .collect();
        assert_eq!(arrows.len(), 4);
        let routing = keyboard_routing(KeyboardMode::Host, false, false, &arrows);
        assert_eq!(routing.key_event_default(), KeyEventDestination::Parent);
        assert!(
            routing
                .key_event_rules()
                .iter()
                .all(|rule| rule.destination == KeyEventDestination::WebView)
        );
        assert_eq!(routing.key_event_rules().len(), 4);
    }

    #[test]
    fn chords_parse_like_match_chord_in_nova_react() {
        assert_eq!(parse_chord("Space"), Some(space()));
        assert_eq!(parse_chord(" space "), Some(space()));
        assert_eq!(
            parse_chord("Shift+Delete"),
            Some(KeyboardChord::new(KeyboardKey::Delete).with_shift())
        );
        assert_eq!(
            parse_chord("mod+z"),
            Some(KeyboardChord::new(KeyboardKey::Z).with_primary_modifier())
        );
        assert_eq!(
            parse_chord("Ctrl+Alt+Meta+ArrowUp"),
            Some(
                KeyboardChord::new(KeyboardKey::ArrowUp)
                    .with_control()
                    .with_alt()
                    .with_command()
            )
        );
        assert_eq!(
            parse_chord("KeyA"),
            Some(KeyboardChord::new(KeyboardKey::A))
        );
        assert_eq!(
            parse_chord("Esc"),
            Some(KeyboardChord::new(KeyboardKey::Escape))
        );
        assert_eq!(
            parse_chord("Digit5"),
            Some(KeyboardChord::new(KeyboardKey::native(
                Some(23),
                Some(0x35)
            )))
        );
        assert_eq!(
            parse_chord("0"),
            Some(KeyboardChord::new(KeyboardKey::native(
                Some(29),
                Some(0x30)
            )))
        );
    }

    #[test]
    fn page_and_home_keys_have_native_codes() {
        assert_eq!(
            parse_chord("PageUp"),
            Some(KeyboardChord::new(KeyboardKey::native(
                Some(0x74),
                Some(0x21)
            )))
        );
        assert_eq!(
            parse_chord("End"),
            Some(KeyboardChord::new(KeyboardKey::native(
                Some(0x77),
                Some(0x23)
            )))
        );
    }

    #[test]
    fn chords_the_routing_cannot_name_are_refused() {
        for chord in ["", "F13", "Hyper+A", "Shift+", "é", "Key"] {
            assert_eq!(parse_chord(chord), None, "{chord:?}");
        }
    }
}
