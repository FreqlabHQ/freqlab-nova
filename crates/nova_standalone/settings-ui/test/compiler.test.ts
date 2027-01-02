// The page builds with React Compiler (vite.config.ts): a component or hook it can't
// compile loses its automatic memoisation without a word.
import { describe, expect, it } from "vitest";

// nova-react's own check, which it doesn't publish.
import { uncompiledFunctions } from "../../../../packages/nova-react/test/compiler";

describe("React Compiler", () => {
  it("compiles every component and hook in the settings page", () => {
    expect(uncompiledFunctions(new URL("../src/", import.meta.url))).toEqual([]);
    // Compiling a whole package takes seconds on a slow CI runner.
  }, 30_000);
});
