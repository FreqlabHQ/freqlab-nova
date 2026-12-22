// Every example editor at its minimum, default and maximum size and the points between:
// nothing spills out of the window, no text is cut off without an ellipsis, no controls
// overlap. Screenshots of each size land in test-results/ (not committed).
import { test, type Page } from "@playwright/test";

import { checkSizes, sizesToCheck, uiSizes } from "./responsive";

type View = { name: string; open?: (page: Page) => Promise<void> };

const tab = (name: string) => async (page: Page) => {
  await page.getByRole("button", { name, exact: true }).click();
};

const EXAMPLES: { name: string; port: number; query?: string; views: View[] }[] = [
  {
    name: "gain",
    port: 4301,
    views: [{ name: "scene" }, { name: "params", open: tab("Parameters") }, { name: "test", open: tab("Test") }],
  },
  { name: "space-delay", port: 4302, views: [{ name: "scene" }, { name: "params", open: tab("Parameters") }] },
  {
    name: "synth",
    port: 4303,
    query: "?replay=none",
    views: [{ name: "synth" }, { name: "params", open: tab("Parameters") }],
  },
  { name: "ducker", port: 4304, views: [{ name: "main" }, { name: "params", open: tab("Parameters") }] },
  { name: "arp", port: 4305, views: [{ name: "arp" }, { name: "params", open: tab("Parameters") }] },
  { name: "drive", port: 4306, views: [{ name: "skin" }] },
];

for (const example of EXAMPLES) {
  const sizes = sizesToCheck(uiSizes(`examples/${example.name}/src-plugin/plugin.toml`));
  test.describe(`${example.name} fits every editor size`, () => {
    for (const view of example.views) {
      test(`${view.name} view`, async ({ page }, testInfo) => {
        await checkSizes(page, testInfo, `http://127.0.0.1:${example.port}/${example.query ?? ""}`, sizes, view.open);
      });
    }
  });
}
