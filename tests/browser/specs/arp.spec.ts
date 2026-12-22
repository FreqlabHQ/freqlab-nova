import { expect, test } from "@playwright/test";

import { expectNoErrors, watchConsole } from "./helpers";

test.describe("Nova Arp in browser mode", () => {
  test("pattern mode edits the plugin data", async ({ page }) => {
    const errors = watchConsole(page);
    await page.goto("/");
    await page.waitForFunction(() => window.__nova?.store.getState().ready === true);
    await page.getByRole("radio", { name: "Pattern" }).click();
    const pattern = page.getByTestId("pattern");
    await expect(pattern).toBeVisible();
    await expect(pattern.getByText("4 steps")).toBeVisible();
    // Step 2: change +7 to +12, then add a step.
    await page.getByRole("button", { name: "Step 2: +12" }).click();
    await page.getByRole("button", { name: "More steps" }).click();
    await expect(pattern.getByText("5 steps")).toBeVisible();
    const data = await page.evaluate(() => window.__nova?.store.getState().data);
    expect(data).toEqual({ pattern: [0, 12, 12, 7, null] });
    expectNoErrors(errors);
  });

  test("rate and knobs use their units", async ({ page }) => {
    await page.goto("/");
    await expect(page.getByRole("radio", { name: "1/16" })).toHaveAttribute("aria-checked", "true");
    await expect(page.locator("[data-knob=tempo] .nova-value")).toHaveText("120 BPM");
    await expect(page.locator("[data-knob=gate] .nova-value")).toHaveText("50 %");
  });
});
