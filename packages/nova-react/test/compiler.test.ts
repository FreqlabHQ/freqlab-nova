// Editors build with React Compiler (the templates' Vite config): a component or hook it
// can't compile loses its automatic memoisation without a word.
import { describe, expect, it } from "vitest";

import { uncompiledFunctions } from "./compiler";

describe("React Compiler", () => {
  it("compiles every component and hook in nova-react", () => {
    expect(uncompiledFunctions(new URL("../src/", import.meta.url))).toEqual([]);
    // Compiling a whole package takes seconds on a slow CI runner.
  }, 30_000);
});
