// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";

import { createMockRackClient } from "../src/mock";
import { createRackSession } from "../src/store";
import type { RackClient } from "../src";

afterEach(() => vi.useRealTimers());

describe("the rack session", () => {
  it("notifies nobody when a poll finds the status unchanged", async () => {
    vi.useFakeTimers();
    const client = createMockRackClient();
    const session = createRackSession(client, { pollMs: 20 });
    const stop = session.start();
    await vi.advanceTimersByTimeAsync(30);
    const listener = vi.fn();
    session.store.subscribe(listener);
    await vi.advanceTimersByTimeAsync(200);
    expect(listener).not.toHaveBeenCalled();
    const before = session.store.getState().status;

    await client.setBypass(true);
    await vi.advanceTimersByTimeAsync(40);
    const after = session.store.getState().status;
    expect(after?.bypass).toBe(true);
    // Only what changed is new.
    expect(after?.scan).toBe(before?.scan);
    expect(listener).toHaveBeenCalledTimes(1);
    stop();
  });

  it("drops a status reply that arrives after a newer one", async () => {
    const mock = createMockRackClient();
    const replies: (() => void)[] = [];
    const client: RackClient = {
      ...mock,
      status: async () => {
        const status = await mock.status();
        await new Promise<void>((resolve) => replies.push(resolve));
        return status;
      },
    };
    const session = createRackSession(client);
    const first = session.refresh();
    await Promise.resolve();
    await mock.setBypass(true);
    const second = session.refresh();
    await Promise.resolve();
    // The second request's reply lands first, then the first's (taken before the bypass).
    replies[1]?.();
    await second;
    replies[0]?.();
    await first;
    expect(session.store.getState().status?.bypass).toBe(true);
  });

  it("stops asking while the page is hidden, and asks at once when it shows again", async () => {
    vi.useFakeTimers();
    const client = createMockRackClient();
    const status = vi.spyOn(client, "status");
    const visibility = vi.spyOn(document, "visibilityState", "get");
    const stop = createRackSession(client, { pollMs: 20 }).start();
    await vi.advanceTimersByTimeAsync(50);
    visibility.mockReturnValue("hidden");
    document.dispatchEvent(new Event("visibilitychange"));
    const whileHidden = status.mock.calls.length;
    await vi.advanceTimersByTimeAsync(200);
    expect(status).toHaveBeenCalledTimes(whileHidden);
    visibility.mockReturnValue("visible");
    document.dispatchEvent(new Event("visibilitychange"));
    expect(status).toHaveBeenCalledTimes(whileHidden + 1);
    stop();
    await vi.advanceTimersByTimeAsync(200);
    expect(status).toHaveBeenCalledTimes(whileHidden + 1);
    visibility.mockRestore();
  });

  it("an action reports its failure and still refreshes", async () => {
    const session = createRackSession(createMockRackClient());
    expect(await session.run((client) => client.load("clap:no.such.plugin"))).toBe(false);
    expect(session.store.getState().failure).toBe("clap:no.such.plugin isn't available");
    expect(session.store.getState().revision).toBe(1);
    expect(await session.run((client) => client.load("clap:com.freqlab.nova-gain"))).toBe(true);
    expect(session.store.getState().failure).toBeNull();
    expect(session.store.getState().status?.plugin?.name).toBe("Nova Gain");
  });
});
