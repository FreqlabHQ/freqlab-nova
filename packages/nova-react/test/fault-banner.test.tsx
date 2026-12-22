// @vitest-environment happy-dom
import type { GeneratedBindings, HelloResponse } from "@freqlab/nova-core";
import { connectBrowser } from "@freqlab/nova-core/browser";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { FAULT_BANNER_LABELS, FaultBanner, mountNovaEditor, NovaProvider, RELOAD_WAIT_MS } from "../src";

const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test",
    name: "Test",
    vendor: "T",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
  },
  params: {},
  signals: {},
};

function runtime(pluginFormat: string): HelloResponse["runtime"] {
  return { os: "macos", pluginFormat, hostName: "Test Host", debug: true };
}

/** A client whose Reload answers `asked`, and the calls it got. */
async function setup(options: { asked?: boolean; format?: string; ui?: React.ReactNode } = {}) {
  const client = connectBrowser(bindings, { signals: [] });
  await client.ready;
  const reload = vi.fn(() => Promise.resolve(options.asked ?? true));
  client.reload = reload;
  client.store.setState({ runtime: runtime(options.format ?? "vst3") });
  render(<NovaProvider client={client}>{options.ui ?? <FaultBanner />}</NovaProvider>);
  const fault = (value: { message: string | null } | null) => act(() => client.store.setState({ fault: value }));
  return { client, reload, fault };
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("FaultBanner", () => {
  it("shows nothing while the processor runs, and an alert once it stopped", async () => {
    const { client, fault } = await setup();
    expect(screen.queryByRole("alert")).toBeNull();
    fault({ message: "index out of bounds" });
    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain(FAULT_BANNER_LABELS.stopped);
    expect(alert.querySelector(".nova-fault-message")?.textContent).toBe("index out of bounds");
    fault(null);
    expect(screen.queryByRole("alert")).toBeNull();
    client.dispose();
  });

  it("shows no panic text when the plugin sends none, as release builds don't", async () => {
    const { client, fault } = await setup();
    fault({ message: null });
    expect(screen.getByRole("alert").querySelector(".nova-fault-message")).toBeNull();
    client.dispose();
  });

  it("has a Reload button the keyboard reaches, which asks for the restart", async () => {
    const { client, reload, fault } = await setup();
    fault({ message: null });
    const button = screen.getByRole("button", { name: "Reload" });
    expect(button.tabIndex).toBe(0);
    button.focus();
    expect(document.activeElement).toBe(button);
    await act(async () => {
      fireEvent.click(button);
      await Promise.resolve();
    });
    expect(reload).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("alert").textContent).toContain(FAULT_BANNER_LABELS.restarting);
    // The restart came: the new processor runs.
    fault(null);
    expect(screen.queryByRole("alert")).toBeNull();
    client.dispose();
  });

  it("says what to do when no restart comes", async () => {
    vi.useFakeTimers();
    const { client, fault } = await setup();
    fault({ message: null });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Reload" }));
      await Promise.resolve();
    });
    act(() => {
      vi.advanceTimersByTime(RELOAD_WAIT_MS);
    });
    expect(screen.getByRole("alert").textContent).toContain(FAULT_BANNER_LABELS.notRestarted);
    // The same fault comes back from a failed restart's next panic: it starts over.
    fault({ message: "again" });
    expect(screen.getByRole("alert").textContent).toContain(FAULT_BANNER_LABELS.stopped);
    client.dispose();
  });

  it("tells the standalone app's user to start audio again", async () => {
    vi.useFakeTimers();
    const { client, fault } = await setup({ format: "standalone" });
    fault({ message: null });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Reload" }));
      await Promise.resolve();
    });
    act(() => {
      vi.advanceTimersByTime(RELOAD_WAIT_MS);
    });
    expect(screen.getByRole("alert").textContent).toContain(FAULT_BANNER_LABELS.notRestartedStandalone);
    client.dispose();
  });

  it("says so at once when the plugin asked nothing", async () => {
    const { client, fault } = await setup({ asked: false });
    fault({ message: null });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Reload" }));
      await Promise.resolve();
    });
    expect(screen.getByRole("alert").textContent).toContain(FAULT_BANNER_LABELS.notRestarted);
    client.dispose();
  });

  it("takes other labels and a class", async () => {
    const { client, fault } = await setup({
      ui: <FaultBanner className="mine" labels={{ stopped: "Angehalten.", reload: "Neu laden" }} />,
    });
    fault({ message: null });
    const alert = screen.getByRole("alert");
    expect(alert.className).toBe("nova-fault-banner mine");
    expect(alert.textContent).toContain("Angehalten.");
    expect(screen.getByRole("button", { name: "Neu laden" })).toBeTruthy();
    client.dispose();
  });
});

describe("mountNovaEditor", () => {
  /** Mounts an editor as a plugin's page does, and its root. */
  async function mount(faultBanner?: boolean) {
    const root = document.createElement("div");
    document.body.append(root);
    const client = await mountNovaEditor({
      bindings,
      App: () => <p>editor</p>,
      production: false,
      smokeLog: false,
      defaultRecording: "none",
      root,
      faultBanner,
    });
    await client.ready;
    return { client, root };
  }

  it("shows the fault banner over every editor by default", async () => {
    const { client, root } = await mount();
    await act(async () => {
      client.store.setState({ fault: { message: null } });
      // The banner's module loads once a processor has stopped.
      await import("../src/FaultBanner");
    });
    await vi.waitFor(() => expect(root.querySelector('[role="alert"].nova-fault-banner')).not.toBeNull());
    expect(root.textContent).toContain("editor");
    client.dispose();
    root.remove();
  });

  it("leaves it out when asked", async () => {
    const { client, root } = await mount(false);
    await act(async () => {
      client.store.setState({ fault: { message: null } });
      await Promise.resolve();
    });
    expect(root.querySelector(".nova-fault-banner")).toBeNull();
    client.dispose();
    root.remove();
  });
});
