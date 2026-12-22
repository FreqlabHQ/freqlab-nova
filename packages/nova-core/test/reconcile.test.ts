import { describe, expect, it } from "vitest";

import { reconcile } from "../src";

describe("reconcile", () => {
  it("keeps every unchanged part of the previous value", () => {
    const previous = { plugin: { name: "Gain", buses: [2, 2] }, scan: { done: 1 }, bypass: false };
    const next = reconcile(previous, { plugin: { name: "Gain", buses: [2, 2] }, scan: { done: 2 }, bypass: false });
    expect(next).not.toBe(previous);
    expect(next.plugin).toBe(previous.plugin);
    expect(next.scan).toEqual({ done: 2 });
  });

  it("is the previous value when nothing changed", () => {
    const previous = { plugin: null, list: [{ id: 1 }] };
    expect(reconcile(previous, { plugin: null, list: [{ id: 1 }] })).toBe(previous);
  });

  it("notices keys that came, went or changed type", () => {
    expect(reconcile<Record<string, number>>({ a: 1 }, { a: 1, b: 2 })).toEqual({ a: 1, b: 2 });
    expect(reconcile<Record<string, number>>({ a: 1, b: 2 }, { a: 1 })).toEqual({ a: 1 });
    expect(reconcile<unknown>([1], { 0: 1 })).toEqual({ 0: 1 });
    expect(reconcile<unknown>({ a: 1 }, null)).toBeNull();
  });
});
