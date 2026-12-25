import type { FrontendRuntime } from "./runtime";

// Building blocks of `installHostKeyRouting`. Only the editable predicate is public, so a
// GUI can extend it.

export type HostFocusRestorer = (target?: EventTarget | null) => void;

/** Whether keyboard input stays in the page while `target` has focus. */
export type EditableElementPredicate = (target: EventTarget | null) => boolean;

// Input types that are operated like buttons or sliders rather than typed into.
// Once the pointer gesture or value change ends, keyboard input can go back to the host.
const NON_TEXT_INPUT_TYPES = new Set([
  "button",
  "checkbox",
  "color",
  "file",
  "hidden",
  "image",
  "radio",
  "range",
  "reset",
  "submit",
]);

/**
 * True only for elements that take typed text: text-like `<input>`,
 * `<textarea>`, contenteditable elements, and anything inside an element marked
 * `data-nova-keys` with no value (or `"all"`): a custom editor that wants every key while
 * it has focus. `data-nova-keys="ArrowUp ArrowDown"` lists chords instead, which
 * nova-react claims without making the element text-like.
 * Keyboard focus stays in the GUI only while one of these is focused.
 *
 * `<select>` is not editable: one that keeps focus after a choice turns the next Space
 * into "reopen the popup" instead of the host's transport shortcut.
 *
 * Matched by `tagName`, not `instanceof`, so it doesn't depend on the realm's DOM
 * constructors.
 */
export function defaultIsEditableElement(target: EventTarget | null): boolean {
  if (target === null || typeof target !== "object") {
    return false;
  }
  const element = target as Partial<HTMLInputElement>;
  if (element.isContentEditable === true) {
    return true;
  }
  if (typeof element.closest === "function") {
    const keys = element.closest("[data-nova-keys]")?.getAttribute("data-nova-keys");
    if (keys !== null && keys !== undefined && (keys.trim() === "" || keys.trim() === "all")) {
      return true;
    }
  }
  switch (element.tagName) {
    case "TEXTAREA":
      return true;
    case "INPUT":
      return !NON_TEXT_INPUT_TYPES.has(element.type ?? "text");
    default:
      return false;
  }
}

export function createHostFocusRestorer(
  runtime: FrontendRuntime,
  isEditableElement: EditableElementPredicate,
): HostFocusRestorer {
  return (target?: EventTarget | null) => {
    if (isEditableElement(target ?? null) || isEditableElement(document.activeElement)) {
      return;
    }
    window.setTimeout(() => {
      if (isEditableElement(document.activeElement)) {
        return;
      }
      // Focus the host refuses stays with the page; the next gesture tries again.
      void runtime.focusHostWindow().catch(() => undefined);
    }, 0);
  };
}
