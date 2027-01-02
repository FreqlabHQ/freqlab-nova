// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from "vitest";

import { connectBrowser, createBrowserTransport } from "../src/browser";
import { connectNova, type NovaClient } from "../src/client";
import { fnv1a32 } from "../src/ids";
import type { ParamSpec } from "../src/params";
import type { GeneratedBindings, ParamMenuItem } from "../src/types";

const gain: ParamSpec = {
  key: "gain",
  id: fnv1a32("gain"),
  name: "Gain",
  kind: "float",
  min: -60,
  max: 12,
  default: 0,
  unit: "dB",
  taper: "linear",
  skew: 1,
  precision: 1,
  choices: [],
  group: "",
  automatable: true,
  bypass: false,
};
const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test.gain",
    name: "Gain",
    vendor: "Test",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
  },
  params: { gain },
  signals: {},
};

/** Records each command the client sends, passing it on. */
function spy(client: NovaClient) {
  const calls: { command: string; args: Record<string, unknown> | undefined }[] = [];
  const invoke = client.runtime.invoke.bind(client.runtime);
  (client.runtime as { invoke: typeof invoke }).invoke = (command: string, args?: Record<string, unknown>) => {
    calls.push({ command, args });
    return invoke(command, args as never);
  };
  return calls;
}

/** The labels of the menu open now, separators as "-". */
function shownItems(): string[] {
  const menu = document.querySelector(".nova-param-menu");
  if (!menu) return [];
  return [...menu.children].map((child) =>
    child.getAttribute("role") === "separator" ? "-" : (child.textContent ?? "").trim(),
  );
}

function clickItem(label: string) {
  const button = [...document.querySelectorAll<HTMLButtonElement>(".nova-param-menu button")].find((candidate) =>
    candidate.textContent?.trim().startsWith(label),
  );
  if (!button) throw new Error(`no "${label}" in the menu`);
  button.click();
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

afterEach(() => {
  document.body.replaceChildren();
});

describe("Nova's own parameter menu", () => {
  it("is drawn where the host has none, with the same items in the same order", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    expect(await client.showParamMenu("gain", 30, 40)).toBe(true);
    expect(shownItems()).toEqual(["Enter Value…", "Reset to Default", "-", "MIDI Learn"]);
    const reset = [...document.querySelectorAll<HTMLButtonElement>(".nova-param-menu button")][1];
    expect(reset?.disabled).toBe(true);
    client.dispose();
  });

  it("resets the parameter, starts MIDI learn and closes on Escape", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    client.begin("gain");
    client.set("gain", -12);
    client.end("gain");
    await client.showParamMenu("gain", 0, 0);
    clickItem("Reset to Default");
    await settle();
    expect(client.store.getState().params.gain?.value).toBe(0);
    expect(document.querySelector(".nova-param-menu")).toBeNull();

    const calls = spy(client);
    await client.showParamMenu("gain", 0, 0);
    clickItem("MIDI Learn");
    await settle();
    expect(calls.find((call) => call.command === "nova.param.menuAction")?.args).toEqual({
      id: gain.id,
      action: 0x8000_0001,
    });
    expect((await client.midiMap())?.learning).toBe("gain");
    await client.showParamMenu("gain", 0, 0);
    expect(shownItems()).toContain("✓Cancel MIDI Learn");
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    expect(document.querySelector(".nova-param-menu")).toBeNull();
    client.dispose();
  });

  it("asks for a value and sets the text typed, or nothing on Escape", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const calls = spy(client);
    await client.showParamMenu("gain", 0, 0);
    clickItem("Enter Value");
    const field = document.querySelector<HTMLInputElement>(".nova-param-value-field");
    expect(field?.value).toBe("0.0 dB");
    field!.value = "-6 dB";
    field!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
    await settle();
    expect(client.store.getState().params.gain?.value).toBe(-6);
    expect(document.querySelector(".nova-param-value-field")).toBeNull();
    expect(calls.filter((call) => call.command === "nova.keyboard.textFocus").map((call) => call.args)).toEqual([
      { focused: true },
      { focused: false },
    ]);

    await client.showParamMenu("gain", 0, 0);
    clickItem("Enter Value");
    const again = document.querySelector<HTMLInputElement>(".nova-param-value-field");
    again!.value = "3 dB";
    again!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await settle();
    expect(client.store.getState().params.gain?.value).toBe(-6);
    client.dispose();
  });

  it("draws nothing when the host shows its own, or when the editor draws its own", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => undefined });
    let hostHasMenu = true;
    const client = connectNova(bindings, {
      signals: [],
      transport: {
        ...browser,
        invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command === "nova.param.contextMenu" && hostHasMenu) return Promise.resolve({ shown: true } as T);
          return browser.invoke<T>(command, args);
        },
      },
    });
    await client.ready;
    expect(await client.showParamMenu("gain", 0, 0)).toBe(true);
    expect(document.querySelector(".nova-param-menu")).toBeNull();

    hostHasMenu = false;
    expect(await client.showParamMenu("gain", 0, 0, { own: false })).toBe(false);
    expect(document.querySelector(".nova-param-menu")).toBeNull();
    const items: ParamMenuItem[] = await client.paramMenu("gain");
    expect(items.map((item) => item.type)).toEqual(["entry", "entry", "separator", "entry"]);
    expect(await client.performParamMenuAction("gain", 0x8000_0001)).toBe(true);
    expect(await client.performParamMenuAction("gain", 7)).toBe(false);
    client.dispose();
  });

  it("opens a submenu the plugin adds", async () => {
    const browser = createBrowserTransport(bindings, { onBatch: () => undefined });
    const client = connectNova(bindings, {
      signals: [],
      transport: {
        ...browser,
        invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command === "nova.param.contextMenu") {
            const items: ParamMenuItem[] = [
              {
                type: "submenu",
                label: "Range",
                items: [{ type: "entry", label: "Wide", action: 8, enabled: true, checked: false }],
              },
            ];
            return Promise.resolve({ shown: false, items } as T);
          }
          return browser.invoke<T>(command, args);
        },
      },
    });
    await client.ready;
    await client.showParamMenu("gain", 0, 0);
    clickItem("Range");
    const menus = document.querySelectorAll(".nova-param-menu");
    expect(menus).toHaveLength(2);
    expect(menus[1]?.textContent).toContain("Wide");
    client.dispose();
  });
});

describe("bus sets", () => {
  it("come with the plugin's hello and its pushes, and the editor asks for one", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    expect(client.store.getState().busConfig).toEqual({ index: 0, names: [] });
    const calls = spy(client);
    expect(await client.requestBusConfig(0)).toBe(true);
    expect(await client.requestBusConfig(3)).toBe(false);
    expect(calls.filter((call) => call.command === "nova.busConfig.request").map((call) => call.args)).toEqual([
      { index: 0 },
      { index: 3 },
    ]);
    client.dispose();
  });
});
