// An editor inside a plugin never runs the browser mode, the web build's engine or a WAM's
// GUI, so `mountNovaEditor` imports them on demand: they must stay out of the first script,
// and the first script within its budget.
import { describe, expect, it } from "vitest";

import { buildEditor, FIRST_SCRIPT_BUDGET_BYTES } from "./editor-bundle";

/** Text only the browser-side code contains: the worklet's source, the web shell's
 * overlay, the WAM relay and the recording format. */
const BROWSER_ONLY = ["registerProcessor", "nova-web-overlay", "novaWamSink", "nova-recording"];

describe("an editor's first script", () => {
  it("leaves the browser, web-engine and WAM code to a chunk loaded outside a plugin", async () => {
    const { first, lazy } = await buildEditor(new URL("./fixtures/editor/main.tsx", import.meta.url));
    for (const text of BROWSER_ONLY) {
      expect(first.includes(text), `the first script contains "${text}"`).toBe(false);
      expect(
        lazy.some((chunk) => chunk.includes(text)),
        `"${text}" is in a lazy chunk`,
      ).toBe(true);
    }
    expect(Buffer.byteLength(first)).toBeLessThanOrEqual(FIRST_SCRIPT_BUDGET_BYTES);
  }, 60_000);
});
