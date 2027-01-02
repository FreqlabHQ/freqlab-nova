// A parameter's menu: the host's own where it has one, Nova's otherwise, drawn in the page
// so it is the same in every format and on every platform. The plugin builds the items
// (`nova.param.contextMenu` answers them when the host shows nothing). The drawing
// (`param-menu-view`) loads with the first menu: an editor doesn't need it at startup.
import type { FrontendRuntime } from "@freqlab/nova-frontend-runtime";

import type { ParamMenuItem } from "../types";
import type { ParamSync } from "./params";
import type { NovaClient } from "./types";

export type ParamMenus = Pick<NovaClient, "showParamMenu" | "paramMenu" | "performParamMenuAction">;

/** What Nova's own menu needs from the client. */
export type ParamMenuDependencies = {
  runtime: FrontendRuntime;
  params: Pick<ParamSync, "spec" | "reset" | "setText">;
  /** The parameter's current text, for the value field. */
  text: (key: string) => string;
  setTextFocus: (focused: boolean) => void;
};

export function createParamMenus(dependencies: ParamMenuDependencies): ParamMenus {
  const { runtime, params } = dependencies;
  const id = (key: string) => params.spec(key).id;
  return {
    async showParamMenu(key, x, y, options) {
      const response = await runtime
        .invoke<{ shown: boolean; items?: ParamMenuItem[] }>("nova.param.contextMenu", {
          id: id(key),
          x,
          y,
          scale: window.devicePixelRatio || 1,
        })
        .catch(() => ({ shown: false, items: undefined }));
      if (response.shown) return true;
      if (options?.own === false || !response.items?.length) return false;
      (await import("./param-menu-view")).showOwnMenu(response.items, key, x, y, dependencies);
      return true;
    },
    paramMenu: (key) =>
      runtime.invoke<{ items: ParamMenuItem[] }>("nova.param.menu", { id: id(key) }).then((response) => response.items),
    performParamMenuAction: (key, action) =>
      runtime.invoke<{ ok: boolean }>("nova.param.menuAction", { id: id(key), action }).then((response) => response.ok),
  };
}
