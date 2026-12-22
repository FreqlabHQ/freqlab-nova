// three.js is four times the rest of an editor, so the DOM controls must paint before it
// arrives: three.js must stay in the lazy scene's chunk, and the first script in budget.
import { describe, expect, it } from "vitest";

// The same build as nova-react's own bundle test, which nova-react doesn't publish.
import { buildEditor, FIRST_SCRIPT_BUDGET_BYTES } from "../../nova-react/test/editor-bundle";

/** Text only three.js contains. */
const THREE_ONLY = ["WebGLRenderer", "BufferGeometry"];

describe("a React Three Fiber editor's first script", () => {
  it("leaves three.js to the scene's chunk", async () => {
    const { first, lazy } = await buildEditor(new URL("./fixtures/editor/main.tsx", import.meta.url));
    for (const text of THREE_ONLY) {
      expect(first.includes(text), `the first script contains "${text}"`).toBe(false);
      expect(
        lazy.some((chunk) => chunk.includes(text)),
        `"${text}" is in a lazy chunk`,
      ).toBe(true);
    }
    expect(Buffer.byteLength(first)).toBeLessThanOrEqual(FIRST_SCRIPT_BUDGET_BYTES);
  }, 120_000);
});
