import { expect, type Page, test } from "@playwright/test";

import { expectNoErrors, watchConsole } from "./helpers";

// The Dev Rack's editor in browser mode (an in-memory rack), from the smallest window the
// rack allows to a very large one: the strip stays one row, drawers cover the editor area
// and reflow, nothing scrolls sideways.
const SIZES = [
  { width: 360, height: 240 },
  { width: 820, height: 560 },
  { width: 1920, height: 1200 },
];

async function noSidewaysScroll(page: Page) {
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  expect(overflow).toBeLessThanOrEqual(0);
}

for (const size of SIZES) {
  test.describe(`Nova Dev Rack at ${size.width}x${size.height}`, () => {
    test.use({ viewport: size });

    test("the browser drawer finds, favourites and loads a plugin", async ({ page }) => {
      const errors = watchConsole(page);
      await page.goto("/");
      const strip = page.getByRole("group", { name: /Rack/ });
      await expect(strip).toBeVisible();
      expect((await strip.boundingBox())?.height).toBe(36);
      await strip.getByRole("button", { name: /No plugin/ }).click();
      const drawer = page.getByRole("dialog", { name: "Plugins" });
      await expect(drawer).toBeVisible();
      const box = await drawer.boundingBox();
      // The drawer covers the whole area below the strip.
      expect(box?.y).toBe(36);
      expect(box?.width).toBe(size.width);
      await noSidewaysScroll(page);
      // An effect rack's browser opens on effects: the instrument shows with the filter off.
      await drawer.getByRole("button", { name: "Effects" }).click();
      await drawer.getByRole("searchbox").fill("surge");
      const rows = drawer.getByRole("listbox").getByRole("option");
      await expect(rows).toHaveCount(1);
      await drawer.getByRole("button", { name: "Favourite Surge XT" }).click();
      await expect(drawer.getByRole("button", { name: "Unfavourite Surge XT" })).toBeVisible();
      await rows.first().dblclick();
      await expect(drawer).toBeHidden();
      await expect(strip.getByRole("button", { name: /Surge XT/ })).toBeVisible();
      // Out of process by default: the editor floats, with a button to bring it forward.
      await expect(page.getByRole("button", { name: "Show the editor" })).toBeVisible();
      expectNoErrors(errors);
    });

    test("routing, macros and diagnostics drawers reflow", async ({ page }) => {
      const errors = watchConsole(page);
      await page.goto("/?plugin=clap:com.freqlab.nova-gain");
      await page.getByRole("button", { name: "Routing" }).click();
      const routing = page.getByRole("dialog", { name: "Routing" });
      await routing.getByRole("button", { name: "Sidechain 1 L to Plug-in in L" }).click();
      await expect(routing.getByRole("button", { name: "Reset" })).toBeVisible();
      await noSidewaysScroll(page);
      await page.getByRole("button", { name: "Macros" }).click();
      const macros = page.getByRole("dialog", { name: "Macros" });
      await macros.getByRole("combobox", { name: "Macro 2 target" }).selectOption({ label: "Drive" });
      await expect(macros.getByRole("combobox", { name: "Macro 2 target" })).toHaveValue("3");
      await noSidewaysScroll(page);
      await page.getByRole("button", { name: "Diagnostics" }).click();
      const diagnostics = page.getByRole("dialog", { name: "Diagnostics" });
      await expect(diagnostics.getByText("Thread rules")).toBeVisible();
      await page.keyboard.press("Escape");
      await expect(diagnostics).toBeHidden();
      await noSidewaysScroll(page);
      expectNoErrors(errors);
    });

    test("a crash shows a one-click reload", async ({ page }) => {
      const errors = watchConsole(page);
      await page.goto("/?plugin=clap:com.freqlab.nova-gain");
      await page.getByRole("button", { name: "Settings" }).click();
      await page.getByRole("button", { name: "Crash it (test)" }).click();
      await page.keyboard.press("Escape");
      const alert = page.getByRole("alert");
      await expect(alert).toContainText("crashed");
      await alert.getByRole("button", { name: "Reload" }).click();
      await expect(alert).toBeHidden();
      expectNoErrors(errors);
    });

    test("wide routing scrolls inside its drawer, its labels in view", async ({ page }) => {
      const errors = watchConsole(page);
      // A 7.1.4 effect: 12 main channels and 4 stereo sidechains into the plugin.
      await page.goto("/?layout=7.1.4&plugin=clap:com.freqlab.nova-gain");
      await page.getByRole("button", { name: "Routing" }).click();
      const input = page.getByRole("table", { name: "Input routing" });
      await expect(input.getByRole("rowheader")).toHaveCount(20);
      await expect(input.getByRole("rowheader", { name: "Input Trr" })).toBeAttached();
      await noSidewaysScroll(page);
      // An instrument's 32 stereo outputs.
      await page.goto("/?kind=instrument&plugin=clap:com.freqlab.nova-gain");
      await page.getByRole("button", { name: "Routing" }).click();
      const output = page.getByRole("table", { name: "Output routing" });
      await expect(output.getByRole("columnheader")).toHaveCount(65);
      const last = output.getByRole("columnheader", { name: "Aux 31 R" });
      await last.scrollIntoViewIfNeeded();
      await expect(last).toBeInViewport();
      // The row labels stay at the left edge as the grid scrolls.
      const label = output.getByRole("rowheader").first();
      await expect(label).toBeInViewport();
      await noSidewaysScroll(page);
      expectNoErrors(errors);
    });

    test("a MIDI effect rack shows its note light, not routing", async ({ page }) => {
      const errors = watchConsole(page);
      await page.goto("/?kind=note-effect");
      const strip = page.getByRole("group", { name: /MIDI FX/ });
      await expect(strip.getByRole("img", { name: "Notes: quiet" })).toBeVisible();
      await expect(strip.getByRole("button", { name: "Routing" })).toHaveCount(0);
      expect((await strip.boundingBox())?.height).toBe(36);
      expectNoErrors(errors);
    });
  });
}
