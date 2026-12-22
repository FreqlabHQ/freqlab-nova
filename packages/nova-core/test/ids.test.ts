import { describe, expect, it } from "vitest";

import { fnv1a32, paramId } from "../src/ids";

describe("ids match Rust", () => {
  // The same values nova_params::fnv1a_32 and param_id give.
  it("hashes UTF-8 bytes, not UTF-16 units", () => {
    expect(fnv1a32("é")).toBe(0x1e9de8c1);
  });

  it("clears the top bit for a parameter ID", () => {
    expect(fnv1a32("mix")).toBe(0xd78f5b61);
    expect(paramId("mix")).toBe(0x578f5b61);
  });
});
