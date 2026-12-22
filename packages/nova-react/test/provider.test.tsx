// @vitest-environment happy-dom
import { connectNova, fnv1a32, type GeneratedBindings } from "@freqlab/nova-core";
import { connectBrowser, createBrowserTransport } from "@freqlab/nova-core/browser";
import { act, cleanup, render } from "@testing-library/react";
import { StrictMode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { NovaProvider } from "../src";

const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test",
    name: "Test",
    vendor: "T",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
  },
  params: {
    gain: {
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
    },
  },
  signals: {},
};

const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, 0)));

/** The listeners added to `target` and not removed since this was called, by event type. */
function countListeners(target: EventTarget) {
  const live: string[] = [];
  const add = vi.spyOn(target, "addEventListener").mockImplementation((type) => {
    live.push(type);
  });
  const remove = vi.spyOn(target, "removeEventListener").mockImplementation((type) => {
    const index = live.indexOf(type);
    if (index >= 0) live.splice(index, 1);
  });
  return {
    live,
    restore() {
      add.mockRestore();
      remove.mockRestore();
    },
  };
}

afterEach(cleanup);

describe("NovaProvider", () => {
  it("removes everything it installed when it unmounts, StrictMode's extra mount included", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const onDocument = countListeners(document);
    const onWindow = countListeners(window);
    const view = render(
      <StrictMode>
        <NovaProvider client={client}>
          <span />
        </NovaProvider>
      </StrictMode>,
    );
    await settle();
    expect(onDocument.live).toContain("keydown");
    view.unmount();
    // React DOM itself listens for selection changes on the document for the page's life.
    expect(onDocument.live.filter((type) => type !== "selectionchange")).toEqual([]);
    expect(onWindow.live).toEqual([]);
    onDocument.restore();
    onWindow.restore();
    client.dispose();
  });

  it("gives its claimed keys back on unmount, and follows a new editor-keys chord", async () => {
    const client = connectBrowser(bindings, { signals: [] });
    await client.ready;
    const claimed: string[][] = [];
    const invoke = client.runtime.invoke.bind(client.runtime);
    client.runtime.invoke = (command: string, args?: Record<string, unknown>) => {
      if (command === "nova.keyboard.capture") claimed.push(args?.chords as string[]);
      return invoke(command, args);
    };
    const view = render(
      <NovaProvider client={client}>
        <span />
      </NovaProvider>,
    );
    await settle();
    expect(claimed[claimed.length - 1]).toEqual(["Mod+Shift+E"]);
    view.rerender(
      <NovaProvider client={client} editorKeysChord="Mod+Alt+K">
        <span />
      </NovaProvider>,
    );
    await settle();
    expect(claimed[claimed.length - 1]).toEqual(["Mod+Alt+K"]);
    view.unmount();
    expect(claimed[claimed.length - 1]).toEqual([]);
    client.dispose();
  });
});

describe("NovaProvider in a plugin", () => {
  /** A client that says it is in a plugin whose runtime context is `context`, the cursors
   * the page asked the plugin to set, and an element with a CSS cursor to point at. */
  async function pluginEditor(context: Record<string, unknown>) {
    const transport = createBrowserTransport(bindings, { onBatch: () => {} });
    const cursors: unknown[] = [];
    const plugin = connectNova(bindings, {
      signals: [],
      transport: {
        ...transport,
        invoke<T>(command: string, args?: Record<string, unknown>) {
          if (command === "get_frontend_runtime_context") return Promise.resolve(context as T);
          if (command === "apply_native_cursor") cursors.push(args?.cursorIntent);
          return transport.invoke<T>(command, args);
        },
      },
    });
    await plugin.ready;
    // A client given its transport doesn't count as inside a host; this one says it is.
    const client = Object.create(plugin, { isNative: { value: true } }) as typeof plugin;
    const view = render(
      <NovaProvider client={client}>
        <button style={{ cursor: "pointer" }} />
      </NovaProvider>,
    );
    await settle();
    const button = view.container.querySelector("button")!;
    const elementFromPoint = vi.spyOn(document, "elementFromPoint").mockReturnValue(button);
    const point = () => button.dispatchEvent(new MouseEvent("pointermove", { bubbles: true }));
    const close = () => {
      view.unmount();
      elementFromPoint.mockRestore();
      plugin.dispose();
    };
    return { cursors, point, close };
  }

  it("has the plugin set the page's cursors where the plugin says the host needs it", async () => {
    const { cursors, point, close } = await pluginEditor({ os: "macos", nativeCursorBridge: true });
    point();
    expect(cursors).toEqual(["pointer"]);
    close();
    // The arrow comes back with the editor's unmount, and nothing listens after it.
    expect(cursors).toEqual(["pointer", "arrow"]);
    point();
    expect(cursors).toEqual(["pointer", "arrow"]);
  });

  it("leaves the cursors to the page everywhere else", async () => {
    const { cursors, point, close } = await pluginEditor({ os: "macos", nativeCursorBridge: false });
    point();
    expect(cursors).toEqual([]);
    close();
  });
});
