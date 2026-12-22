import { describe, expect, it } from "vitest";

import fixture from "../../../tests/fixtures/param-format.json";
import { fnv1a32 } from "../src/ids";
import { denormalize, formatValue, normalize, parseText, type ParamSpec } from "../src/params";

type FixtureSpec = (typeof fixture.params)[keyof typeof fixture.params];

const fixtureSpecs: Record<string, ParamSpec> = Object.fromEntries(
  Object.entries(fixture.params).map(([key, spec]: [string, FixtureSpec]) => [
    key,
    {
      ...spec,
      key,
      id: fnv1a32(key),
      name: key,
      group: "",
      automatable: true,
      bypass: key === "bypass",
    } as ParamSpec,
  ]),
);

function spec(key: string): ParamSpec {
  const found = fixtureSpecs[key];
  if (!found) throw new Error(`the fixture has no parameter "${key}"`);
  return found;
}

describe("shared parameter fixture (same cases as crates/nova_params)", () => {
  it.each(fixture.format as [string, number, string][])("formats %s %d as %s", (key, plain, text) => {
    expect(formatValue(spec(key), plain)).toBe(text);
  });

  it.each(fixture.parse as [string, string, number | null][])("parses %s %j", (key, text, expected) => {
    const value = parseText(spec(key), text);
    if (expected === null) expect(value).toBeUndefined();
    else expect(value).toBeCloseTo(expected, 9);
  });

  it.each(fixture.normalize as [string, number, number][])("normalizes %s %d", (key, plain, expected) => {
    expect(normalize(spec(key), plain)).toBeCloseTo(expected, 9);
  });

  it.each(fixture.denormalize as [string, number, number][])("denormalizes %s %d", (key, t, expected) => {
    expect(denormalize(spec(key), t)).toBeCloseTo(expected, 6);
  });
});

describe("ids", () => {
  it("matches the Rust FNV-1a reference values", () => {
    expect(fnv1a32("")).toBe(0x811c9dc5);
    expect(fnv1a32("a")).toBe(0xe40c292c);
    expect(fnv1a32("foobar")).toBe(0xbf9cf968);
  });
});
