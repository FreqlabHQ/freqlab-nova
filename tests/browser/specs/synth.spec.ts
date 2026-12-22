import { expect, test } from "@playwright/test";

import { expectNoErrors, litFraction, watchConsole } from "./helpers";

test.describe("Nova Synth in browser mode", () => {
  test("replays the demo: notes light the keyboard and the scope draws", async ({ page }) => {
    const errors = watchConsole(page);
    await page.goto("/");
    await expect(page.locator(".brand-version")).toContainText("demo replay");
    // The recording starts with the saw wave selected and the filter at 1.80 kHz.
    await expect(page.getByRole("radio", { name: "Saw" })).toHaveAttribute("aria-checked", "true");
    await expect(page.locator("[data-knob=cutoff] .nova-value")).toHaveText("1.80 kHz");
    // A chord plus the arpeggio: at least three keys lit at some point.
    await expect
      .poll(async () => Number(await page.getByTestId("keys").getAttribute("data-active")), { timeout: 5_000 })
      .toBeGreaterThanOrEqual(3);
    const lit = page.locator(".synth-keys [data-on]");
    await expect(lit.first()).toBeVisible();
    await expect.poll(() => litFraction(page, "[data-testid=scope]"), { timeout: 5_000 }).toBeGreaterThan(0.01);
    expectNoErrors(errors);
  });

  test("notes arrive as key, velocity, channel and id groups", async ({ page }) => {
    await page.goto("/");
    await page.waitForFunction(() => window.__nova?.store.getState().ready === true);
    const keys = await page.evaluate(async () => {
      const buffer = window.__nova?.signals.get("notes");
      const seen = new Set<number>();
      for (let i = 0; i < 40; i += 1) {
        await new Promise((resolve) => setTimeout(resolve, 50));
        const data = buffer?.data ?? new Float32Array();
        for (let k = 0; k + 3 < data.length; k += 4) seen.add(data[k] ?? -1);
      }
      return [...seen].sort((a, b) => a - b);
    });
    // The first bar is C major (48, 52, 55) with its arpeggio two octaves up.
    expect(keys).toEqual(expect.arrayContaining([48, 52, 55]));
    expect(keys.every((key) => Number.isInteger(key) && key >= 0 && key < 128)).toBe(true);
  });

  test("wave buttons and typed values change parameters", async ({ page }) => {
    await page.goto("/?replay=none");
    await page.getByRole("radio", { name: "Square" }).click();
    await expect(page.getByRole("radio", { name: "Square" })).toHaveAttribute("aria-checked", "true");
    const attack = page.locator("[data-knob=attack]");
    await attack.locator(".nova-value").click();
    await attack.locator("input").fill("1.2 s");
    await page.keyboard.press("Enter");
    await expect(attack.locator(".nova-value")).toHaveText("1.20 s");
    await page.getByRole("button", { name: "Parameters", exact: true }).click();
    await expect(page.locator(".nova-param-row[data-param=wave]")).toContainText("Square");
  });
});

test.describe("Nova Synth presets in browser mode", () => {
  test("loading a factory preset sets every parameter and resets the rest", async ({ page }) => {
    await page.goto("/?replay=none");
    await page.waitForFunction(() => window.__nova?.store.getState().ready === true);
    const presets = await page.evaluate(() => window.__nova?.presets.map((preset) => preset.name));
    expect(presets).toEqual(["Warm Pad", "Pluck", "Sub Bass"]);
    await page.evaluate(() => window.__nova?.loadPreset("03-sub-bass"));
    await expect(page.locator("[data-knob=cutoff] .nova-value")).toHaveText("600 Hz");
    await expect(page.getByRole("radio", { name: "Sine" })).toHaveAttribute("aria-checked", "true");
    await page.evaluate(() => window.__nova?.loadPreset("02-pluck"));
    await expect(page.locator("[data-knob=voices] .nova-value")).toHaveText("8");
  });
});
