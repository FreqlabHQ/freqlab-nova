// @vitest-environment happy-dom
import { connectNova, fnv1a32, type GeneratedBindings } from "@freqlab/nova-core";
import { createBrowserTransport } from "@freqlab/nova-core/browser";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { NovaProvider, ResizeHandle, ZoomMenu } from "../src";

const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test.resize",
    name: "Resize",
    vendor: "T",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
  },
  params: {},
  signals: {
    "output.peak": { key: "output.peak", id: fnv1a32("output.peak"), kind: "peak", source: "output", size: 1 },
  },
};

type Call = { command: string; request: Record<string, number> | undefined };

/** A client on the browser-mode transport, recording every command that goes through it
 * (the resize commands go straight to the transport, not through `runtime.invoke`). */
async function connect({ resizable }: { resizable?: boolean } = {}) {
  const calls: Call[] = [];
  const browser = createBrowserTransport(bindings, { onBatch: () => undefined, onLoop: () => undefined });
  const client = connectNova(bindings, {
    signals: [],
    transport: {
      invoke: async <T,>(command: string, args?: Record<string, unknown>): Promise<T> => {
        calls.push({ command, request: args?.request as Call["request"] });
        const answer = await browser.invoke<Record<string, unknown>>(command, args);
        // As a plugin answers: its plugin.toml says whether the editor resizes.
        if (command === "nova.hello" && resizable !== undefined) {
          const plugin = answer.plugin as Record<string, unknown>;
          return { ...answer, plugin: { ...plugin, ui: { option: "dom", size: [400, 300], resizable } } } as T;
        }
        return answer as T;
      },
      createChannel: browser.createChannel.bind(browser),
    },
  });
  await client.ready;
  return { client, calls, stop: () => (client.dispose(), browser.stop()) };
}

const last = <T,>(items: T[]): T | undefined => items[items.length - 1];

function pointer(type: string, target: EventTarget, screenX: number, screenY: number, pointerId = 1) {
  target.dispatchEvent(new PointerEvent(type, { pointerId, screenX, screenY, bubbles: true, cancelable: true }));
}

const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, 20)));

describe("ResizeHandle", () => {
  afterEach(cleanup);

  it("asks the host for the size the drag reaches, as one native drag", async () => {
    const { client, calls, stop } = await connect();
    const { container, unmount } = render(
      <NovaProvider client={client}>
        <ResizeHandle className="mine" data-testid="grip" />
      </NovaProvider>,
    );
    const grip = container.querySelector(".nova-resize-handle") as HTMLElement;
    expect(grip.className).toBe("nova-resize-handle mine");
    expect(grip.getAttribute("data-testid")).toBe("grip");
    // happy-dom has no pointer capture; the bridge listens on the window for the rest.
    grip.setPointerCapture ??= () => undefined;
    const [width, height] = [window.innerWidth, window.innerHeight];

    pointer("pointerdown", grip, 500, 400);
    pointer("pointermove", window, 530, 410);
    // Another pointer is not this drag.
    pointer("pointermove", window, 900, 900, 2);
    pointer("pointermove", window, 560, 380);
    pointer("pointerup", window, 560, 380);
    await settle();

    const begin = calls.find((call) => call.command === "begin_gui_resize_drag");
    expect(begin?.request).toMatchObject({ width, height });
    const dragId = begin?.request?.dragId;
    expect(dragId).toBeGreaterThan(0);
    const requests = calls.filter((call) => call.command === "request_gui_resize");
    expect(requests.length).toBeGreaterThan(0);
    // The last request is where the pointer ended: 60 wider, 20 shorter.
    expect(last(requests)?.request).toEqual({ width: width + 60, height: height - 20, dragId });
    for (const request of requests) expect(request.request?.width).toBeLessThanOrEqual(width + 60);
    // The native drag ends once, after the last size went out.
    const order = calls.map((call) => call.command).filter((command) => command.includes("resize"));
    expect(last(order)).toBe("end_gui_resize_drag");
    expect(order.filter((command) => command === "end_gui_resize_drag")).toHaveLength(1);
    expect(last(calls.filter((call) => call.command === "end_gui_resize_drag"))?.request).toEqual({ dragId });

    // Moves after the drag, or after the handle is gone, ask for no size.
    const resizes = () => calls.filter((call) => call.command.includes("resize")).length;
    const before = resizes();
    pointer("pointermove", window, 700, 700);
    unmount();
    pointer("pointerdown", grip, 0, 0);
    pointer("pointermove", window, 50, 50);
    await settle();
    expect(resizes()).toBe(before);
    stop();
  });

  it("a cancelled drag ends the native drag without a final size", async () => {
    const { client, calls, stop } = await connect();
    const { container } = render(
      <NovaProvider client={client}>
        <ResizeHandle />
      </NovaProvider>,
    );
    const grip = container.querySelector(".nova-resize-handle") as HTMLElement;
    grip.setPointerCapture ??= () => undefined;
    pointer("pointerdown", grip, 100, 100);
    pointer("pointercancel", window, 300, 300);
    await settle();
    expect(calls.filter((call) => call.command === "request_gui_resize")).toHaveLength(0);
    expect(calls.filter((call) => call.command === "end_gui_resize_drag")).toHaveLength(1);
    stop();
  });
});

describe("ResizeHandle when plugin.toml says resizable = false", () => {
  afterEach(cleanup);

  it("renders nothing", async () => {
    const { client, stop } = await connect({ resizable: false });
    const { container } = render(
      <NovaProvider client={client}>
        <ResizeHandle />
      </NovaProvider>,
    );
    expect(container.querySelector(".nova-resize-handle")).toBeNull();
    stop();
  });
});

describe("ZoomMenu", () => {
  afterEach(cleanup);

  it("zooms the editor to the step picked and lists a saved zoom that isn't a step", async () => {
    const { client, stop } = await connect();
    const { container } = render(
      <NovaProvider client={client}>
        <ZoomMenu />
      </NovaProvider>,
    );
    const menu = container.querySelector("select.nova-zoom") as HTMLSelectElement;
    expect(menu.value).toBe("1");
    expect([...menu.options].map((option) => option.text)).toEqual(["75%", "100%", "125%", "150%", "200%"]);
    await act(async () => {
      fireEvent.change(menu, { target: { value: "1.5" } });
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(client.store.getState().userScale).toBe(1.5);
    expect(menu.value).toBe("1.5");
    // A session saved at 110 % (another step list, or set in code) shows as it is.
    act(() => client.store.setState({ userScale: 1.1 }));
    expect(menu.value).toBe("1.1");
    expect([...menu.options].map((option) => option.text)).toContain("110%");
    await act(() => client.setUserScale(1));
    stop();
  });
});
