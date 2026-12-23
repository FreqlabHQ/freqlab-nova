import { expect, it } from "vitest";

import { createResizeController } from "../src/resize-controller";
import { createFrontendRuntime, type FrontendTransport } from "../src/runtime";

type Call = { command: string; args: Record<string, unknown> | undefined };

/** A transport whose resize requests wait until `answer` is called; every call is recorded. */
function slowResizeTransport() {
  const calls: Call[] = [];
  const pending: (() => void)[] = [];
  const transport: FrontendTransport = {
    invoke: <T>(command: string, args?: Record<string, unknown>) => {
      calls.push({ command, args });
      if (command !== "request_gui_resize") return Promise.resolve({ ok: true } as T);
      return new Promise<T>((resolve) => pending.push(() => resolve({ ok: true } as T)));
    },
    createChannel: (onMessage) => ({ onmessage: onMessage }),
  };
  /** Answers the oldest resize request, then lets the controller send the next. */
  const answer = async () => {
    pending.shift()?.();
    await new Promise((resolve) => setTimeout(resolve, 0));
  };
  return { calls, transport, answer };
}

const commands = (calls: Call[]) => calls.map((call) => call.command);

it("sends one resize at a time, the latest size next, and ends the drag after the last", async () => {
  const fake = slowResizeTransport();
  const controller = createResizeController(createFrontendRuntime(fake.transport));

  controller.begin({ dragId: 1, width: 400, height: 300, screenX: 0, screenY: 0 });
  expect(controller.move({ screenX: 10, screenY: 10 })).toBe(true);
  controller.move({ screenX: 20, screenY: 20 });
  controller.move({ screenX: 30.4, screenY: 30.6 });
  controller.end();
  expect(commands(fake.calls)).toEqual(["begin_gui_resize_drag", "request_gui_resize"]);

  await fake.answer();
  // The sizes asked for while the first was in flight: only the latest is sent.
  expect(fake.calls.slice(2)).toEqual([
    { command: "request_gui_resize", args: { request: { width: 430, height: 331, dragId: 1 } } },
  ]);

  await fake.answer();
  expect(commands(fake.calls).slice(3)).toEqual(["end_gui_resize_drag"]);
  expect(controller.move({ screenX: 40, screenY: 40 })).toBe(false);
});

it("a cancelled drag ends at once and sends nothing more", async () => {
  const fake = slowResizeTransport();
  const controller = createResizeController(createFrontendRuntime(fake.transport));

  controller.begin({ dragId: 2, width: 400, height: 300, screenX: 0, screenY: 0 });
  controller.cancel();
  await fake.answer();
  expect(commands(fake.calls)).toEqual(["begin_gui_resize_drag", "end_gui_resize_drag"]);
});
