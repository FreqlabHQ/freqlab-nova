import { expect, test } from "@playwright/test";

import { expectNoErrors, watchConsole } from "./helpers";

test.describe("Nova Ducker in browser mode", () => {
  test("loads its controls and toggles sidechain listen", async ({ page }) => {
    const errors = watchConsole(page);
    await page.goto("/");
    await expect(page.locator("[data-knob=threshold] .nova-value")).toHaveText("-24.0 dB");
    await expect(page.locator("[data-knob=ratio] .nova-value")).toHaveText("4.0 :1");
    const listen = page.getByRole("switch", { name: /sidechain/ });
    await listen.click();
    await expect(listen).toHaveAttribute("aria-checked", "true");
    // Typed text in a custom unit parses back to the value.
    const ratio = page.locator("[data-knob=ratio]");
    await ratio.locator(".nova-value").click();
    await ratio.locator("input").fill("8:1");
    await page.keyboard.press("Enter");
    await expect(ratio.locator(".nova-value")).toHaveText("8.0 :1");
    expectNoErrors(errors);
  });
});
