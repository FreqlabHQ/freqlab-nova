// Host key routing for Nova editors.
//
// - "host" (default): the native layer sends every key to the host before the page sees
//   it, key-ups included, so Space, computer-keyboard MIDI and host shortcuts work while
//   the editor has focus. The page keeps the keys it claims: every key while a text field
//   or a `data-nova-keys` element has focus, chords from useKeyCapture, and a control's own
//   keys while it has keyboard focus (Tab, a screen reader, editor keys), never after a
//   plain click.
// - "editor": the page keeps every key while it has focus, except an unclaimed Space.
// - "js": the frontend runtime's installHostKeyRouting. Focus returns to the host after
//   every gesture, and a stray Space is dropped.
//
// "Editor keys" are a user's temporary switch to editor routing in host mode: the toggle
// chord (EDITOR_KEYS_CHORD) or an EditorKeysToggle turns them on, and Escape or focus
// leaving the editor turns them off, so the keyboard is never trapped (WCAG 2.1.2).
import { matchesChord, type KeyboardMode, type NovaClient } from "@freqlab/nova-core";
import { defaultIsEditableElement, installHostKeyRouting, type HostKeyRouting } from "@freqlab/nova-frontend-runtime";

/** The chord that hands the keyboard to the editor in host mode, and back. Chosen to be
 * free in common hosts' default key maps; `NovaProvider`/`mountNovaEditor` take another
 * (`editorKeysChord`), or `null` to turn it off. */
export const EDITOR_KEYS_CHORD = "Mod+Shift+E";

const withShift = (keys: readonly string[]) => [...keys, ...keys.map((key) => `Shift+${key}`)];

/** A slider's keys (arrows, Page, Home/End), Shift for fine steps included. */
export const SLIDER_KEYS: readonly string[] = withShift([
  "ArrowUp",
  "ArrowDown",
  "ArrowLeft",
  "ArrowRight",
  "PageUp",
  "PageDown",
  "Home",
  "End",
]);
/** A radio group's or tab list's keys. */
export const CHOICE_KEYS: readonly string[] = [
  "ArrowUp",
  "ArrowDown",
  "ArrowLeft",
  "ArrowRight",
  "Home",
  "End",
  "Space",
  "Enter",
];
/** A button's or switch's keys. */
export const BUTTON_KEYS: readonly string[] = ["Space", "Enter"];

const ROLE_KEYS: Readonly<Record<string, readonly string[]>> = {
  slider: SLIDER_KEYS,
  spinbutton: SLIDER_KEYS,
  scrollbar: SLIDER_KEYS,
  radio: CHOICE_KEYS,
  tab: CHOICE_KEYS,
  option: CHOICE_KEYS,
  menuitem: CHOICE_KEYS,
  combobox: CHOICE_KEYS,
  listbox: CHOICE_KEYS,
  button: BUTTON_KEYS,
  switch: BUTTON_KEYS,
  checkbox: BUTTON_KEYS,
  link: ["Enter"],
};

const keyList = (value: string) => value.split(/[\s,]+/).filter(Boolean);

function implicitRole(element: Element): string | undefined {
  const tag = element.tagName.toLowerCase();
  if (tag === "button") return "button";
  if (tag === "select") return "combobox";
  if (tag === "a" && element.hasAttribute("href")) return "link";
  if (tag === "input") {
    const type = (element.getAttribute("type") ?? "text").toLowerCase();
    if (type === "range") return "slider";
    if (type === "checkbox") return "checkbox";
    if (type === "radio") return "radio";
    if (type === "button" || type === "submit" || type === "reset") return "button";
  }
  return undefined;
}

/**
 * The chords a focused element claims from the host in host mode. In order:
 *
 * 1. `data-nova-keys="ArrowUp ArrowDown"` on it or an ancestor: those, however it got focus.
 *    (An empty `data-nova-keys` makes it a text-like element instead: every key.)
 * 2. Otherwise nothing after a plain click (`keyboardFocus` false): keys stay with the host.
 * 3. `data-nova-focus-keys` on it or an ancestor: those while keyboard-focused, or none for
 *    `"none"`.
 * 4. Its role's keys: a slider's arrows, Page and Home/End; a radio's or tab's arrows; a
 *    button's Space and Enter.
 */
export function focusKeysFor(element: Element, keyboardFocus: boolean): string[] {
  const always = element.closest("[data-nova-keys]")?.getAttribute("data-nova-keys")?.trim();
  if (always && always !== "all") return keyList(always);
  if (!keyboardFocus) return [];
  const focusKeys = element.closest("[data-nova-focus-keys]")?.getAttribute("data-nova-focus-keys")?.trim();
  if (focusKeys !== undefined) return focusKeys === "none" ? [] : keyList(focusKeys);
  const role = element.getAttribute("role") ?? implicitRole(element);
  return [...(ROLE_KEYS[role ?? ""] ?? [])];
}

/** How a control takes keys from the host in host mode (the `wantsKeys` prop):
 * - `"keyboard"` (default): its own keys while it has keyboard focus (Tab, a screen
 *   reader, editor keys), never after a plain click;
 * - `"always"`: its own keys whenever it has focus, a click included (arrows step a knob
 *   after clicking it, at the cost of those keys in the host while it is focused);
 * - `"never"`: none, even with keyboard focus;
 * - a list of chords (`["ArrowUp", "ArrowDown"]`): those, whenever it has focus. */
export type WantsKeys = "keyboard" | "always" | "never" | readonly string[];

/** The data attributes that carry `wantsKeys` to the keyboard controller. */
export function wantsKeysAttributes(
  wantsKeys: WantsKeys | undefined,
  ownKeys: readonly string[],
): { "data-nova-keys"?: string; "data-nova-focus-keys"?: string } {
  if (wantsKeys === undefined || wantsKeys === "keyboard") return {};
  if (wantsKeys === "never") return { "data-nova-focus-keys": "none" };
  const list = wantsKeys === "always" ? ownKeys : wantsKeys;
  return list.length ? { "data-nova-keys": list.join(" ") } : { "data-nova-focus-keys": "none" };
}

/** A pointer press this recent before a focus means the focus came from the pointer. */
const POINTER_FOCUS_MS = 600;

export type KeyboardControllerOptions = {
  /** The editor-keys chord; `null` turns it off. Default `EDITOR_KEYS_CHORD`. */
  editorKeysChord?: string | null;
};

/**
 * Host key routing for one editor (see the file comment). It does nothing until `start`;
 * `stop` removes every listener and gives the claimed keys back, and it can start again.
 * `NovaProvider` runs it.
 */
export class KeyboardController {
  private routing: HostKeyRouting | undefined;
  private removeTextFocusTracking: (() => void) | undefined;
  private mode: KeyboardMode = "host";
  private lastPointerDown = Number.NEGATIVE_INFINITY;
  private lastKeyDown = Number.NEGATIVE_INFINITY;
  private releaseFocusClaim: (() => void) | undefined;
  private releaseChordClaim: (() => void) | undefined;
  private readonly editorKeysChord: string | null;
  private removeListeners: (() => void) | undefined;
  /** How many times `stop` has run: an `apply` that was waiting for the plugin across a
   * stop must not claim keys nothing would release. */
  private stops = 0;

  constructor(
    private readonly client: NovaClient,
    options: KeyboardControllerOptions = {},
  ) {
    this.editorKeysChord = options.editorKeysChord === undefined ? EDITOR_KEYS_CHORD : options.editorKeysChord;
  }

  /**
   * Starts routing keys, in the mode the plugin declares (the store has it before the
   * plugin answers); `apply` follows with the mode the session saved. Call it before other
   * key listeners are added: in "js" mode the frontend runtime's IME isolation has to see
   * keys first. A "js" mode that only `apply` brings is installed then, after them.
   */
  start(): void {
    if (this.removeListeners) return;
    this.mode = this.client.store.getState().keyboardMode;
    if (this.mode === "js") this.routing = installHostKeyRouting(this.client.runtime);
    this.removeListeners = this.listen();
  }

  /** Returns focus to the host after a programmatic edit ends (JS mode only). */
  restoreHostFocus(): void {
    this.routing?.restoreHostFocus();
  }

  /** The mode keys are routed in: the one `start` found in the store, or the last one
   * given to `apply`. */
  currentMode(): KeyboardMode {
    return this.mode;
  }

  /**
   * Routes keys in `mode` and tells the plugin, which answers with the mode in effect (the
   * store's `keyboardMode`); then claims the focused element's keys. `NovaProvider` applies
   * the session's mode once connected; call it to switch modes.
   */
  async apply(mode: KeyboardMode): Promise<void> {
    this.mode = mode;
    if (mode === "js") {
      this.removeTextFocusTracking?.();
      this.removeTextFocusTracking = undefined;
      this.routing ??= installHostKeyRouting(this.client.runtime);
    } else {
      this.routing?.dispose();
      this.routing = undefined;
      this.removeTextFocusTracking ??= this.trackTextFocus();
    }
    // The toggle chord has to reach the page to turn editor keys on in host mode.
    this.releaseChordClaim?.();
    this.releaseChordClaim =
      mode === "host" && this.editorKeysChord ? this.client.claimKeys([this.editorKeysChord]) : undefined;
    const { stops } = this;
    await this.client.setKeyboardMode(mode, defaultIsEditableElement(document.activeElement));
    if (stops === this.stops) this.claimForFocus(document.activeElement);
  }

  /** Whether the user has handed the keyboard to the editor (host mode). */
  editorKeys(): boolean {
    return this.client.store.getState().editorKeys;
  }

  /** Hands the keyboard to the editor, or back to the host. */
  async setEditorKeys(on: boolean): Promise<void> {
    await this.client.setEditorKeys(on);
  }

  /** Whether the focus that just moved came from the keyboard or assistive technology
   * rather than the pointer: a key was pressed since the last pointer press, or there was
   * no pointer press just before. Tracked from input events rather than `:focus-visible`,
   * which macOS 12's WebKit doesn't have and which a script-moved focus doesn't always
   * match. */
  isKeyboardFocus(): boolean {
    return this.lastKeyDown > this.lastPointerDown || performance.now() - this.lastPointerDown > POINTER_FOCUS_MS;
  }

  private claimForFocus(target: EventTarget | null): void {
    this.releaseFocusClaim?.();
    this.releaseFocusClaim = undefined;
    if (!(target instanceof Element) || defaultIsEditableElement(target)) return;
    const keys = focusKeysFor(target, this.isKeyboardFocus());
    if (keys.length) this.releaseFocusClaim = this.client.claimKeys(keys);
  }

  private listen(): () => void {
    const onPointerDown = () => {
      this.lastPointerDown = performance.now();
    };
    const onFocusIn = (event: FocusEvent) => this.claimForFocus(event.target);
    const onFocusOut = (event: FocusEvent) => {
      if (event.relatedTarget === null) this.claimForFocus(null);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      this.lastKeyDown = performance.now();
      if (!this.editorKeysChord || event.repeat || !matchesChord(event, this.editorKeysChord)) return;
      if (this.mode !== "host") return;
      event.preventDefault();
      void this.setEditorKeys(!this.editorKeys());
    };
    // Bubble phase, so a component that uses Escape itself (a value field cancelling) can
    // stop it first.
    const onEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || !this.editorKeys()) return;
      if (defaultIsEditableElement(event.target)) return;
      void this.setEditorKeys(false);
    };
    const onBlur = () => {
      if (this.editorKeys()) void this.setEditorKeys(false);
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("focusin", onFocusIn, true);
    document.addEventListener("focusout", onFocusOut, true);
    document.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("keydown", onEscape);
    window.addEventListener("blur", onBlur);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("focusin", onFocusIn, true);
      document.removeEventListener("focusout", onFocusOut, true);
      document.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("keydown", onEscape);
      window.removeEventListener("blur", onBlur);
    };
  }

  private trackTextFocus(): () => void {
    const onFocusIn = (event: FocusEvent) => {
      if (defaultIsEditableElement(event.target)) this.client.setTextFocus(true);
    };
    const onFocusOut = (event: FocusEvent) => {
      if (defaultIsEditableElement(event.target) && !defaultIsEditableElement(event.relatedTarget)) {
        this.client.setTextFocus(false);
      }
    };
    document.addEventListener("focusin", onFocusIn, true);
    document.addEventListener("focusout", onFocusOut, true);
    return () => {
      document.removeEventListener("focusin", onFocusIn, true);
      document.removeEventListener("focusout", onFocusOut, true);
    };
  }

  /** Removes every listener and gives every claimed key back; `start` can run again. */
  stop(): void {
    this.stops += 1;
    this.routing?.dispose();
    this.routing = undefined;
    this.removeTextFocusTracking?.();
    this.removeTextFocusTracking = undefined;
    this.releaseFocusClaim?.();
    this.releaseFocusClaim = undefined;
    this.releaseChordClaim?.();
    this.releaseChordClaim = undefined;
    this.removeListeners?.();
    this.removeListeners = undefined;
  }
}
