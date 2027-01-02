// Nova's own parameter menu, drawn in the page (`param-menu`), and the field for typing a
// value. Loaded on demand.
import type { ParamMenuItem } from "../types";
import type { ParamMenuDependencies } from "./param-menu";

/** Draws Nova's menu for parameter `key` at (x, y) and runs the entry picked: a reset, a
 * field for typing the value, or the plugin's action. */
export function showOwnMenu(
  items: ParamMenuItem[],
  key: string,
  x: number,
  y: number,
  { runtime, params, text, setTextFocus }: ParamMenuDependencies,
): () => void {
  return openMenu({
    items,
    x,
    y,
    pick(action) {
      if (action === "reset") params.reset(key);
      else if (action === "enterValue")
        openValueField({ x, y, text: text(key), setTextFocus, commit: (typed) => params.setText(key, typed) });
      else void runtime.invoke("nova.param.menuAction", { id: params.spec(key).id, action }).catch(() => undefined);
    },
  });
}

/** Closes the menu or value field open now, if one is. */
let closeOpen: (() => void) | undefined;

/** The menu's look; a page restyles it with `.nova-param-menu` rules or these variables. */
const MENU_STYLE = [
  "position:fixed",
  "z-index:2147483647",
  "min-width:160px",
  "margin:0",
  "padding:4px",
  "box-sizing:border-box",
  "border-radius:6px",
  "background:var(--nova-menu-background,#24262b)",
  "color:var(--nova-menu-color,#e8e8ea)",
  "border:1px solid var(--nova-menu-border,#3a3d44)",
  "box-shadow:0 6px 24px rgba(0,0,0,0.35)",
  "font:12px/1.4 var(--nova-menu-font,system-ui,sans-serif)",
  "user-select:none",
].join(";");
const ITEM_STYLE = [
  "display:flex",
  "align-items:center",
  "gap:8px",
  "width:100%",
  "padding:4px 10px",
  "border:0",
  "border-radius:4px",
  "background:transparent",
  "color:inherit",
  "font:inherit",
  "text-align:left",
  "white-space:nowrap",
  "cursor:default",
].join(";");
const HIGHLIGHT = "var(--nova-menu-highlight,#3b6fd8)";

/** Keeps a box of `width` × `height` at (x, y) inside the page. */
function placeWithin(element: HTMLElement, x: number, y: number) {
  const width = element.offsetWidth;
  const height = element.offsetHeight;
  const left = Math.max(0, Math.min(x, window.innerWidth - width));
  const top = Math.max(0, Math.min(y, window.innerHeight - height));
  element.style.left = `${left}px`;
  element.style.top = `${top}px`;
}

/** Closes the open menu on Escape or a press outside it, with `close` on every path. */
function dismissable(root: HTMLElement, close: () => void) {
  const onPointer = (event: PointerEvent) => {
    if (!root.contains(event.target as Node)) close();
  };
  const onKey = (event: KeyboardEvent) => {
    if (event.key === "Escape") {
      event.preventDefault();
      close();
    }
  };
  document.addEventListener("pointerdown", onPointer, true);
  document.addEventListener("keydown", onKey, true);
  window.addEventListener("blur", close);
  return () => {
    document.removeEventListener("pointerdown", onPointer, true);
    document.removeEventListener("keydown", onKey, true);
    window.removeEventListener("blur", close);
  };
}

/** Draws `items` at (x, y); `pick` runs with the chosen entry's action. */
export function openMenu({
  items,
  x,
  y,
  pick,
}: {
  items: ParamMenuItem[];
  x: number;
  y: number;
  pick: (action: "enterValue" | "reset" | number) => void;
}): () => void {
  closeOpen?.();
  const root = document.createElement("div");
  root.className = "nova-param-menu-layer";
  document.body.append(root);
  let stopDismissing = () => {};
  const close = () => {
    stopDismissing();
    root.remove();
    if (closeOpen === close) closeOpen = undefined;
  };
  const list = (entries: ParamMenuItem[], at: { x: number; y: number }, depth: number) => {
    const menu = document.createElement("div");
    menu.className = "nova-param-menu";
    menu.setAttribute("role", "menu");
    menu.style.cssText = MENU_STYLE;
    menu.dataset.depth = String(depth);
    const closeDeeper = () => {
      for (const deeper of root.querySelectorAll<HTMLElement>(".nova-param-menu")) {
        if (Number(deeper.dataset.depth) > depth) deeper.remove();
      }
    };
    for (const item of entries) {
      if (item.type === "separator") {
        const line = document.createElement("div");
        line.setAttribute("role", "separator");
        line.style.cssText = "height:1px;margin:4px 6px;background:var(--nova-menu-border,#3a3d44)";
        menu.append(line);
        continue;
      }
      const button = document.createElement("button");
      button.type = "button";
      button.style.cssText = ITEM_STYLE;
      const tick = document.createElement("span");
      tick.style.cssText = "width:10px;flex:none";
      const label = document.createElement("span");
      label.style.cssText = "flex:1";
      label.textContent = item.label;
      button.append(tick, label);
      button.addEventListener("pointerenter", () => {
        button.style.background = HIGHLIGHT;
        if (item.type === "entry") closeDeeper();
      });
      button.addEventListener("pointerleave", () => (button.style.background = "transparent"));
      if (item.type === "entry") {
        button.setAttribute("role", item.checked ? "menuitemcheckbox" : "menuitem");
        if (item.checked) {
          button.setAttribute("aria-checked", "true");
          tick.textContent = "✓";
        }
        button.disabled = !item.enabled;
        if (!item.enabled) button.style.opacity = "0.45";
        button.addEventListener("click", () => {
          close();
          pick(item.action);
        });
      } else {
        button.setAttribute("role", "menuitem");
        button.setAttribute("aria-haspopup", "menu");
        const arrow = document.createElement("span");
        arrow.textContent = "›";
        button.append(arrow);
        const open = () => {
          closeDeeper();
          const box = button.getBoundingClientRect();
          list(item.items, { x: box.right, y: box.top - 4 }, depth + 1);
        };
        button.addEventListener("pointerenter", open);
        button.addEventListener("click", open);
      }
      menu.append(button);
    }
    root.append(menu);
    placeWithin(menu, at.x, at.y);
    return menu;
  };
  const first = list(items, { x, y }, 0);
  first.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus({ preventScroll: true });
  stopDismissing = dismissable(root, close);
  closeOpen = close;
  return close;
}

/**
 * A field for typing a parameter's value at (x, y): Enter or leaving it sets the text (if it
 * is non-empty and changed), Escape cancels. Keys stay in the page while it has focus.
 */
export function openValueField({
  x,
  y,
  text,
  setTextFocus,
  commit,
}: {
  x: number;
  y: number;
  text: string;
  setTextFocus: (focused: boolean) => void;
  commit: (text: string) => Promise<void>;
}): () => void {
  closeOpen?.();
  const input = document.createElement("input");
  input.className = "nova-param-menu nova-param-value-field";
  input.type = "text";
  input.value = text;
  input.setAttribute("aria-label", "Value");
  input.style.cssText = `${MENU_STYLE};min-width:120px;padding:4px 8px;user-select:text;outline:none`;
  document.body.append(input);
  placeWithin(input, x, y);
  let done = false;
  const finish = (set: boolean) => {
    if (done) return;
    done = true;
    const typed = input.value.trim();
    input.remove();
    setTextFocus(false);
    if (closeOpen === cancel) closeOpen = undefined;
    // Text the plugin refuses leaves the value as it was.
    if (set && typed && typed !== text.trim()) commit(typed).catch(() => undefined);
  };
  const cancel = () => finish(false);
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      finish(true);
    } else if (event.key === "Escape") {
      event.preventDefault();
      finish(false);
    }
  });
  input.addEventListener("blur", () => finish(true));
  setTextFocus(true);
  input.focus({ preventScroll: true });
  input.select();
  closeOpen = cancel;
  return cancel;
}
