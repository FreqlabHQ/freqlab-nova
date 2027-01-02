// The context menu a hosted plugin asks for (right-click on one of its controls): the
// rack's items, then the plugin's. Submenus open as columns side by side, so a small
// window never clips them.
import { type KeyboardEvent, type ReactNode, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";

import { useRack, useRackStatus } from "./context";
import type { MenuChoice, MenuItem, PopupMenuStatus } from "./types";

/** What a menu shows: the rack's items, the plugin's, and where it was asked for. */
export type ShownMenu = Pick<PopupMenuStatus, "host" | "plugin" | "x">;

/** Whose item it is: the rack's or the plugin's. */
type Origin = "Host" | "Plugin";
type Item = { origin: Origin; item: MenuItem };

/** The top menu: the rack's items, a separator, then the plugin's. */
function topItems(menu: ShownMenu): Item[] {
  const host = menu.host.map((item): Item => ({ origin: "Host", item }));
  const plugin = menu.plugin.map((item): Item => ({ origin: "Plugin", item }));
  const between: Item[] = host.length && plugin.length ? [{ origin: "Host", item: "Separator" }] : [];
  return [...host, ...between, ...plugin];
}

/** Whether the keyboard stops on an item: an enabled entry, check or submenu. */
function focusable({ item }: Item): boolean {
  if (item === "Separator" || "Title" in item) return false;
  const fields = "Entry" in item ? item.Entry : "Check" in item ? item.Check : item.Submenu;
  return fields.enabled;
}

/** The next item the keyboard stops on from `from` going `step` (wrapping round), or the
 * first (`from` -1, `step` 1) and last (`from` the length, `step` -1). */
function nextFocusable(items: Item[], from: number, step: 1 | -1): number | undefined {
  for (let offset = 1; offset <= items.length; offset += 1) {
    const index = (((from + step * offset) % items.length) + items.length) % items.length;
    const item = items[index];
    if (item && focusable(item)) return index;
  }
  return undefined;
}

/** The columns shown: the top menu, then each submenu opened along `open`. */
function columns(top: Item[], open: number[]): { label: string; items: Item[] }[] {
  const shown = [{ label: "Context menu", items: top }];
  for (const index of open) {
    const parent = shown[shown.length - 1]?.items[index];
    if (!parent || parent.item === "Separator" || !("Submenu" in parent.item)) break;
    const { label, items } = parent.item.Submenu;
    shown.push({ label, items: items.map((item) => ({ origin: parent.origin, item })) });
  }
  return shown;
}

/** Where across the page the plugin was clicked, when it says: the editor's pixels are the
 * page's times the screen's scale outside macOS, whose editors count in points as pages do. */
function clickedAt(x: number | null | undefined): number | null {
  if (x === null || x === undefined || !Number.isFinite(x)) return null;
  const mac = /Mac/.test(navigator.platform);
  const scale = mac ? 1 : window.devicePixelRatio || 1;
  return Math.round(x / scale);
}

/**
 * A context menu as the rack reports it. Pointer: click an item to choose it, hover a
 * submenu to open it. Keyboard: Up, Down, Home and End move through a column; Right, Enter
 * or Space open a submenu, Left or Escape close it; Enter or Space choose an item. Escape
 * in the top column, Tab, or a click outside close the menu without a choice.
 */
export function ContextMenu({ menu, onChoose }: { menu: ShownMenu; onChoose: (choice: MenuChoice) => void }) {
  const top = topItems(menu);
  // The submenu opened in each column, from the top.
  const [open, setOpen] = useState<number[]>([]);
  const shown = columns(top, open);
  const root = useRef<HTMLDivElement>(null);
  // The menu goes under where it was asked for, moved left as far as it must to fit its
  // width (submenus open included) inside the page; where the stylesheet has it otherwise.
  const clicked = clickedAt(menu.x);
  const columnCount = shown.length;
  useLayoutEffect(() => {
    const element = root.current;
    if (!element) return;
    if (clicked === null) {
      element.style.left = "";
      return;
    }
    const room = element.offsetParent?.clientWidth ?? window.innerWidth;
    element.style.left = `${Math.max(8, Math.min(clicked, room - element.offsetWidth - 8))}px`;
  }, [clicked, columnCount]);
  const items = useRef(new Map<string, HTMLButtonElement>());
  // The item to focus once it is drawn: `column:index`.
  const toFocus = useRef<string | null>(null);
  useLayoutEffect(() => {
    const target = toFocus.current === null ? undefined : items.current.get(toFocus.current);
    if (!target) return;
    toFocus.current = null;
    target.focus();
  });

  const choose = useRef(onChoose);
  useLayoutEffect(() => {
    choose.current = onChoose;
  });
  const dismiss = useCallback(() => choose.current("Dismissed"), []);

  // Opening puts the keyboard on the first item; closing gives it back.
  useEffect(() => {
    const opener = document.activeElement;
    const first = nextFocusable(topItems(menu), -1, 1);
    if (first !== undefined) items.current.get(`0:${first}`)?.focus();
    else root.current?.focus();
    return () => {
      if (opener instanceof HTMLElement && opener.isConnected) opener.focus();
    };
  }, [menu]);

  useEffect(() => {
    const outside = (event: PointerEvent) => {
      if (event.target instanceof Node && root.current?.contains(event.target)) return;
      dismiss();
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [dismiss]);

  const openSubmenu = (column: number, index: number, focus: boolean) => {
    const next = [...open.slice(0, column), index];
    setOpen(next);
    if (!focus) return;
    const submenu = columns(top, next)[column + 1];
    const first = submenu ? nextFocusable(submenu.items, -1, 1) : undefined;
    if (first !== undefined) toFocus.current = `${column + 1}:${first}`;
  };

  const closeTo = (column: number) => {
    const parent = open[column - 1];
    setOpen(open.slice(0, column - 1));
    if (parent !== undefined) toFocus.current = `${column - 1}:${parent}`;
  };

  const pick = ({ origin, item }: Item) => {
    if (item === "Separator" || "Title" in item || "Submenu" in item) return;
    const action = "Entry" in item ? item.Entry.action : item.Check.action;
    choose.current(origin === "Host" ? { Host: action } : { Plugin: action });
  };

  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>, column: number, index: number, entry: Item) => {
    const list = shown[column]?.items ?? [];
    const submenu = entry.item !== "Separator" && "Submenu" in entry.item;
    let to: number | undefined;
    switch (event.key) {
      case "ArrowDown":
        to = nextFocusable(list, index, 1);
        break;
      case "ArrowUp":
        to = nextFocusable(list, index, -1);
        break;
      case "Home":
        to = nextFocusable(list, -1, 1);
        break;
      case "End":
        to = nextFocusable(list, list.length, -1);
        break;
      case "ArrowRight":
        if (submenu) openSubmenu(column, index, true);
        break;
      case "ArrowLeft":
        if (column > 0) closeTo(column);
        break;
      case "Escape":
        if (column > 0) closeTo(column);
        else dismiss();
        break;
      case "Tab":
        dismiss();
        break;
      default:
        return;
    }
    // A drawer behind the menu closes on Escape too: this one is the menu's.
    event.preventDefault();
    event.stopPropagation();
    if (to !== undefined) items.current.get(`${column}:${to}`)?.focus();
  };

  const row = (entry: Item, column: number, index: number): ReactNode => {
    const { item } = entry;
    if (item === "Separator") return <li key={index} role="separator" className="nhk-menu-separator" />;
    if ("Title" in item) {
      return (
        <li key={index} role="presentation" className="nhk-menu-title">
          {item.Title.title}
        </li>
      );
    }
    const key = `${column}:${index}`;
    const ref = (element: HTMLButtonElement | null) => {
      if (element) items.current.set(key, element);
      else items.current.delete(key);
    };
    const common = {
      ref,
      type: "button" as const,
      className: "nhk-menu-item",
      tabIndex: -1,
      onKeyDown: (event: KeyboardEvent<HTMLButtonElement>) => onKeyDown(event, column, index, entry),
    };
    if ("Submenu" in item) {
      const expanded = open[column] === index;
      return (
        <li key={index} role="none">
          <button
            {...common}
            role="menuitem"
            aria-haspopup="menu"
            aria-expanded={expanded}
            disabled={!item.Submenu.enabled}
            onClick={() => openSubmenu(column, index, true)}
            onPointerEnter={() => openSubmenu(column, index, false)}
          >
            <span className="nhk-menu-check" aria-hidden />
            <span className="nhk-menu-label">{item.Submenu.label}</span>
            <span aria-hidden>›</span>
          </button>
        </li>
      );
    }
    const check = "Check" in item ? item.Check : null;
    const fields = "Entry" in item ? item.Entry : item.Check;
    return (
      <li key={index} role="none">
        <button
          {...common}
          role={check ? "menuitemcheckbox" : "menuitem"}
          aria-checked={check ? check.checked : undefined}
          disabled={!fields.enabled}
          onClick={() => pick(entry)}
          onPointerEnter={() => {
            if (open.length > column) setOpen(open.slice(0, column));
          }}
        >
          <span className="nhk-menu-check" aria-hidden>
            {check?.checked ? "✓" : ""}
          </span>
          <span className="nhk-menu-label">{fields.label}</span>
        </button>
      </li>
    );
  };

  return (
    <div
      ref={root}
      className="nhk-menu"
      tabIndex={-1}
      // A menu with nothing to choose has the keyboard itself.
      onKeyDown={(event) => {
        if (event.key !== "Escape" && event.key !== "Tab") return;
        event.preventDefault();
        event.stopPropagation();
        dismiss();
      }}
    >
      {shown.map((menuColumn, column) => (
        <ul key={column} role="menu" aria-label={menuColumn.label} className="nhk-menu-column">
          {menuColumn.items.map((entry, index) => row(entry, column, index))}
        </ul>
      ))}
    </div>
  );
}

/** The context menu a hosted plugin asked for, while it is open; what the user does with it
 * goes back to the rack. */
export function RackMenu() {
  const { run } = useRack();
  const menu = useRackStatus((status) => status?.menu ?? null);
  // Hidden as soon as the user chose, rather than at the next status.
  const [chosen, setChosen] = useState<PopupMenuStatus | null>(null);
  if (!menu || menu === chosen) return null;
  return (
    <ContextMenu
      key={JSON.stringify(menu)}
      menu={menu}
      onChoose={(choice) => {
        setChosen(menu);
        void run((client) => client.chooseMenuItem(choice));
      }}
    />
  );
}
