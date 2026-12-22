import { expect, it } from "vitest";

import { createFrontendRuntime, type FrontendTransport } from "../src/runtime";

type Call = { command: string; args: Record<string, unknown> | undefined };

/** A transport that records each call and answers with it. */
function fakeTransport() {
  const calls: Call[] = [];
  const transport: FrontendTransport = {
    invoke: async <T>(command: string, args?: Record<string, unknown>) => {
      calls.push({ command, args });
      return { command, args } as T;
    },
    createChannel: (onMessage) => ({ onmessage: onMessage }),
  };
  return { calls, transport };
}

it("uses the injected transport for commands and channels", async () => {
  const fake = fakeTransport();
  const runtime = createFrontendRuntime(fake.transport);
  const onMessage = () => undefined;

  const channel = runtime.createChannel(onMessage);
  const response = await runtime.invoke("product_command", { channel });

  expect(channel.onmessage).toBe(onMessage);
  expect(fake.calls).toEqual([{ command: "product_command", args: { channel } }]);
  expect(response).toEqual({ command: "product_command", args: { channel } });
});

it("keeps host commands on the injected transport", async () => {
  const fake = fakeTransport();
  const runtime = createFrontendRuntime(fake.transport);

  await runtime.writeToLog({ level: "info", message: "ready" });
  await runtime.focusHostWindow();
  await runtime.requestGuiResize({ width: 640, height: 480 });

  expect(fake.calls).toEqual([
    { command: "write_to_log", args: { entry: { level: "info", message: "ready" } } },
    { command: "focus_host_window", args: undefined },
    { command: "request_gui_resize", args: { request: { width: 640, height: 480 } } },
  ]);
});
