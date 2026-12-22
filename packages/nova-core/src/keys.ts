// Key chords ("Shift+Space", "Mod+Z") and the keyboard routing a plugin's native layer
// applies, so browser mode can behave as an editor in a host does.
import type { KeyboardMode } from "./types";

/** The parts of a key event a chord is matched against. */
export type ChordEvent = Pick<KeyboardEvent, "key" | "code" | "shiftKey" | "altKey" | "ctrlKey" | "metaKey">;

/** Whether `event` is `chord`: "Shift+Space", "Mod+Z" (Cmd on macOS, Ctrl elsewhere), "KeyA",
 * "ArrowUp". Keys are KeyboardEvent.code names or single keys; modifiers must match exactly. */
export function matchesChord(event: ChordEvent, chord: string): boolean {
  const parts = chord.split("+").map((part) => part.trim().toLowerCase());
  const key = parts.pop() ?? "";
  const want = new Set(parts);
  const mods = {
    shift: event.shiftKey,
    alt: event.altKey,
    ctrl: event.ctrlKey,
    meta: event.metaKey,
  };
  const mac = typeof navigator !== "undefined" && navigator.platform.includes("Mac");
  const primary = want.has("mod") || want.has("primary");
  for (const [name, down] of Object.entries(mods)) {
    const wanted =
      want.has(name) || (name === "alt" && want.has("option")) || (primary && name === (mac ? "meta" : "ctrl"));
    if (wanted !== down) return false;
  }
  const eventKey = event.key === " " ? "space" : event.key.toLowerCase();
  const code = event.code.toLowerCase();
  const shortCode = code.replace(/^key/, "").replace(/^digit/, "");
  return key === eventKey || key === code || key === shortCode || (key === "esc" && eventKey === "escape");
}

/** What the native layer routes keys by: the mode, a focused text field, the user's
 * editor keys and the chords the page claimed. */
export type KeyRouting = {
  mode: KeyboardMode;
  /** A text field (or `data-nova-keys` element) has focus: every key reaches the page. */
  textFocused: boolean;
  /** The user handed the keyboard to the editor; in `"host"` mode it then routes as `"editor"`. */
  editorKeys: boolean;
  /** Chords the page claimed (`claimKeys`): they reach the page in every mode. */
  claimed: readonly string[];
};

const MODIFIER_KEYS = new Set(["Shift", "Control", "Alt", "Meta", "CapsLock", "Fn"]);

/** Whether a key press reaches the page or goes to the host, as the plugin's native layer
 * decides (crates/nova_plugin/src/editor/keyboard.rs, the same precedence). */
export function keyReachesPage(routing: KeyRouting, event: ChordEvent): boolean {
  if (routing.textFocused || MODIFIER_KEYS.has(event.key)) return true;
  const mode = routing.editorKeys && routing.mode === "host" ? "editor" : routing.mode;
  const claimed = routing.claimed.some((chord) => matchesChord(event, chord));
  if (mode === "js") return true;
  if (mode === "editor") return claimed || !matchesChord(event, "Space");
  return claimed;
}
