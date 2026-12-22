import { describe, expect, it } from "vitest";

import { keyReachesPage, matchesChord, type ChordEvent, type KeyRouting } from "../src/keys";

const key = (key: string, code: string, mods: Partial<ChordEvent> = {}): ChordEvent => ({
  key,
  code,
  shiftKey: false,
  altKey: false,
  ctrlKey: false,
  metaKey: false,
  ...mods,
});
const routing = (overrides: Partial<KeyRouting> = {}): KeyRouting => ({
  mode: "host",
  textFocused: false,
  editorKeys: false,
  claimed: [],
  ...overrides,
});

describe("chords", () => {
  it("match keys, codes and exact modifiers", () => {
    expect(matchesChord(key(" ", "Space"), "Space")).toBe(true);
    expect(matchesChord(key(" ", "Space", { shiftKey: true }), "Space")).toBe(false);
    expect(matchesChord(key("Z", "KeyZ", { shiftKey: true, ctrlKey: true, metaKey: true }), "Ctrl+Meta+Shift+Z")).toBe(
      true,
    );
    expect(matchesChord(key("1", "Digit1"), "Digit1")).toBe(true);
    expect(matchesChord(key("Escape", "Escape"), "Esc")).toBe(true);
    expect(matchesChord(key("ArrowUp", "ArrowUp", { altKey: true }), "Option+ArrowUp")).toBe(true);
  });
});

describe("host key routing (as the native layer applies it)", () => {
  const up = key("ArrowUp", "ArrowUp");
  const space = key(" ", "Space");

  it("sends unclaimed keys to the host in host mode", () => {
    expect(keyReachesPage(routing(), up)).toBe(false);
    expect(keyReachesPage(routing({ claimed: ["ArrowUp"] }), up)).toBe(true);
    expect(
      keyReachesPage(routing({ claimed: ["ArrowUp"] }), key("ArrowUp", "ArrowUp", { shiftKey: true })),
      "Shift+ArrowUp is its own chord",
    ).toBe(false);
    expect(keyReachesPage(routing({ textFocused: true }), space)).toBe(true);
    expect(keyReachesPage(routing(), key("Shift", "ShiftLeft", { shiftKey: true })), "modifiers alone").toBe(true);
  });

  it("gives the page every key but Space with editor keys or in editor mode", () => {
    for (const keys of [routing({ editorKeys: true }), routing({ mode: "editor" })]) {
      expect(keyReachesPage(keys, up)).toBe(true);
      expect(keyReachesPage(keys, key("Tab", "Tab"))).toBe(true);
      expect(keyReachesPage(keys, space)).toBe(false);
      expect(keyReachesPage({ ...keys, claimed: ["Space"] }, space)).toBe(true);
    }
    expect(keyReachesPage(routing({ mode: "js" }), space)).toBe(true);
  });
});
