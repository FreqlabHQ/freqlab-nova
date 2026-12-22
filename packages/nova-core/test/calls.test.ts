import type { FrontendRuntime } from "@freqlab/nova-frontend-runtime";
import { afterEach, describe, expect, it, vi } from "vitest";

import { createPluginCalls } from "../src/client/calls";

/** A runtime whose `invoke` answers from `answer`. */
function runtimeAnswering(answer: (command: string) => Promise<unknown>): FrontendRuntime {
  return { invoke: (command: string) => answer(command) } as unknown as FrontendRuntime;
}

describe("fire-and-forget calls", () => {
  afterEach(() => vi.restoreAllMocks());

  it("pass the reply on and never reject", async () => {
    const calls = createPluginCalls(runtimeAnswering(async () => ({ value: 3 })));
    const replies: unknown[] = [];
    await expect(calls.notify("nova.param.reset", {}, (reply) => replies.push(reply))).resolves.toBeUndefined();
    expect(replies).toEqual([{ value: 3 }]);
  });

  it("warn once per failing command, and say no more until it has succeeded again", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    let fail = true;
    const calls = createPluginCalls(
      runtimeAnswering(async () => {
        if (fail) throw new Error("plugin closing");
        return { ok: true };
      }),
    );
    await calls.notify("nova.param.set");
    await calls.notify("nova.param.set");
    await calls.notify("nova.param.end");
    expect(warn.mock.calls.map(([message]): unknown => message)).toEqual([
      "[nova] nova.param.set failed: plugin closing",
      "[nova] nova.param.end failed: plugin closing",
    ]);

    fail = false;
    await calls.notify("nova.param.set");
    fail = true;
    await calls.notify("nova.param.set");
    expect(warn).toHaveBeenCalledTimes(3);
  });

  it("report a failed operation that isn't a single command under its name", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const calls = createPluginCalls(runtimeAnswering(async () => undefined));
    await calls.settle("resize", Promise.reject(new Error("refused")));
    expect(warn).toHaveBeenCalledWith("[nova] resize failed: refused");
  });

  it("let a reply handler's exception fail as itself, and still report the command's next failure", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    let fail = false;
    const calls = createPluginCalls(
      runtimeAnswering(async () => {
        if (fail) throw new Error("plugin closing");
        return { value: 3 };
      }),
    );
    const bug = new Error("listener bug");
    const handled = calls.notify("nova.param.set", {}, () => {
      throw bug;
    });
    await expect(handled).rejects.toBe(bug);
    expect(warn).not.toHaveBeenCalled();

    fail = true;
    await calls.notify("nova.param.set");
    expect(warn.mock.calls).toEqual([["[nova] nova.param.set failed: plugin closing"]]);
  });
});
