// The hosted plugin's parameters with the rack's own actions for each (map to a macro,
// learn a MIDI controller, remove the mapping): the items a plugin's context menu shows,
// offered here for every format, as some plugins' editors show no host items.
import { useState } from "react";

import { useRack } from "./context";
import { ContextMenu, type ShownMenu } from "./menu";
import type { MacroList, MappableParam, MenuChoice } from "./types";

/** A parameter as the user knows it: its group path, then its name. */
export const paramLabel = (param: MappableParam) => (param.module ? `${param.module} / ${param.name}` : param.name);

/** The macros mapped to a parameter, as the user numbers them: `Macros 1, 3`. */
function mappedText(data: MacroList, param: MappableParam): string {
  const numbers = data.macros
    .filter((macro) => macro.paramId === param.id && macro.present)
    .map((macro) => macro.index + 1);
  if (!numbers.length) return "";
  return `${numbers.length > 1 ? "Macros" : "Macro"} ${numbers.join(", ")}`;
}

/**
 * The hosted plugin's parameters, each with the rack's actions in a menu, as a plugin's
 * context menu has them. `data` is `client.macros()`'s answer; nothing shows without the
 * rack's items or parameters.
 */
export function HostedParams({ data }: { data: MacroList }) {
  const { run } = useRack();
  // The open menu and its parameter, kept as opened while the list refreshes.
  const [open, setOpen] = useState<{ param: number; menu: ShownMenu } | null>(null);
  const items = data.paramMenu ?? [];
  if (!items.length || !data.params.length) return null;
  const choose = (param: MappableParam, choice: MenuChoice) => {
    setOpen(null);
    if (choice === "Dismissed" || !("Host" in choice)) return;
    void run((client) => client.paramAction(param.id, choice.Host));
  };
  return (
    <section className="nhk-params" aria-label="Parameters">
      <h3 className="nhk-params-title">Parameters</h3>
      <ul className="nhk-param-list">
        {data.params.map((param) => {
          const label = paramLabel(param);
          const menu = open?.param === param.id ? open.menu : null;
          return (
            <li key={param.id} className="nhk-param-row">
              <span className="nhk-param-name">{label}</span>
              <span className="nhk-muted">{mappedText(data, param)}</span>
              <button
                type="button"
                className="nhk-button nhk-small"
                aria-label={`Actions for ${label}`}
                aria-haspopup="menu"
                aria-expanded={menu !== null}
                onClick={() => setOpen(menu ? null : { param: param.id, menu: { host: items, plugin: [], x: null } })}
              >
                ⋯
              </button>
              {menu ? <ContextMenu menu={menu} onChoose={(choice) => choose(param, choice)} /> : null}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
