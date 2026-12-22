// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";

import type { WebEngine } from "../src/web";
import { mountWebShell } from "../src/web-shell";

afterEach(() => vi.restoreAllMocks());

describe("the web shell's MIDI button", () => {
  /** The shell of an instrument whose MIDI devices open as `enableMidiInput` says. */
  function midiButton(enableMidiInput: WebEngine["enableMidiInput"]) {
    const parent = document.createElement("div");
    const engine = { kind: "instrument", enableMidiInput } as WebEngine;
    const remove = mountWebShell(engine, { config: { format: "nova-web", version: 1, wasm: "plugin.wasm" }, parent });
    const button = parent.querySelector<HTMLButtonElement>(".nova-web-bar button");
    if (!button) throw new Error("the shell has no MIDI button");
    return { button, remove };
  }

  it("is pressed once the devices are open", async () => {
    const { button, remove } = midiButton(async () => true);
    button.click();
    await vi.waitFor(() => expect(button.getAttribute("aria-pressed")).toBe("true"));
    expect(button.title).toBe("Play from connected MIDI devices");
    remove();
  });

  it("says so where the browser has no MIDI", async () => {
    const { button, remove } = midiButton(async () => false);
    button.click();
    await vi.waitFor(() => expect(button.title).toBe("This browser doesn't offer MIDI devices"));
    expect(button.getAttribute("aria-pressed")).toBe("false");
    remove();
  });

  it("logs a refusal and gives that as the reason, not a missing feature", async () => {
    const warned = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const { button, remove } = midiButton(async () => {
      throw new Error("Permission denied");
    });
    button.click();
    await vi.waitFor(() =>
      expect(button.title).toBe("MIDI devices couldn't be opened (the browser may have refused permission)"),
    );
    expect(button.getAttribute("aria-pressed")).toBe("false");
    expect(warned.mock.calls).toEqual([["[nova] opening MIDI devices failed: Permission denied"]]);
    remove();
  });
});
