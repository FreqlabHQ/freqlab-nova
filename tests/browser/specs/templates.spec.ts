// Every template (both kinds, every editor option) at sizes across the templates' [ui]
// min_size..max_size: nothing spills out of the window, no clipped text, no overlaps.
// Build the projects first: `node tests/browser/templates/build.mjs`.
import { test } from "@playwright/test";

import { TEMPLATE_PROJECTS } from "../templates/projects.mjs";
import { checkSizes, sizesToCheck, uiSizes } from "./responsive";

// The size range `nova new` wrote into a project (the template itself leaves it to the
// `--ui` option); every template project gets the same one.
const sizes = sizesToCheck(uiSizes("target/template-tests/effect-dom/src-plugin/plugin.toml"));

for (const { name } of TEMPLATE_PROJECTS) {
  test.describe(`the ${name} template fits every editor size`, () => {
    for (const view of ["main", "params"]) {
      test(`${view} view`, async ({ page }, testInfo) => {
        await checkSizes(page, testInfo, `/${name}/`, sizes, async (page) => {
          if (view === "params") await page.getByRole("button", { name: "Parameters", exact: true }).click();
        });
      });
    }
  });
}
