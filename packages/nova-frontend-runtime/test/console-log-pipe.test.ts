import { expect, it } from "vitest";

import { formatConsoleArgs } from "../src/console-log-pipe";

it("writes console arguments as one line", () => {
  expect(formatConsoleArgs([])).toBe("");
  expect(formatConsoleArgs(["gain", -6, true, null, undefined, 10n, { unit: "dB" }])).toBe(
    'gain -6 true null undefined 10n {"unit":"dB"}',
  );
});

it("writes an object that appears twice in full both times", () => {
  const range = { min: 0, max: 1 };
  expect(formatConsoleArgs([{ gain: range, mix: range, list: [range, range] }])).toBe(
    '{"gain":{"min":0,"max":1},"mix":{"min":0,"max":1},"list":[{"min":0,"max":1},{"min":0,"max":1}]}',
  );
});

it("marks only an object inside itself as circular", () => {
  const node: Record<string, unknown> = { name: "root" };
  node.child = { parent: node, sibling: { name: "leaf" } };
  node.self = node;
  expect(formatConsoleArgs([node])).toBe(
    '{"name":"root","child":{"parent":"[Circular]","sibling":{"name":"leaf"}},"self":"[Circular]"}',
  );
});

it("writes a buffer as its type and length, not its contents", () => {
  const samples = new Float32Array(48_000);
  expect(formatConsoleArgs(["block", samples])).toBe("block Float32Array(48000)");
  expect(formatConsoleArgs([{ samples, raw: samples.buffer, view: new DataView(samples.buffer, 0, 8) }])).toBe(
    '{"samples":"Float32Array(48000)","raw":"ArrayBuffer(192000)","view":"DataView(8)"}',
  );
});

it("cuts a long message and says how much is missing", () => {
  const message = formatConsoleArgs(["x".repeat(5000)]);
  expect(message).toBe(`${"x".repeat(4096)}... (904 more characters)`);
});
