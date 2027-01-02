// Editors build with React Compiler (the templates' Vite config): a component or hook it
// can't compile loses its automatic memoisation without a word.
import { describe, expect, it } from "vitest";

// The same check as nova-react's own, which nova-react doesn't publish.
import { uncompiledFunctions } from "../../nova-react/test/compiler";

describe("React Compiler", () => {
  it("compiles every component and hook in nova-host-kit", () => {
    expect(uncompiledFunctions(new URL("../src/", import.meta.url))).toEqual([]);
    // Compiling a whole package takes seconds on a slow CI runner.
  }, 30_000);
});
