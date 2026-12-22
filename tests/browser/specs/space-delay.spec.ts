import { expect, test } from "@playwright/test";

import { expectNoErrors, litFraction, watchConsole } from "./helpers";

test.describe("Space Delay in browser mode", () => {
  test("replays the demo recording, including its parameter settings", async ({ page }) => {
    const errors = watchConsole(page);
    await page.goto("/");
    await expect(page.locator(".brand-version")).toContainText("demo replay");
    // Starting values come from the recording, not the plugin.toml defaults.
    await expect(page.locator(".nova-value")).toHaveText(["375 ms", "60 %", "40 %", "80 %", "6.50 kHz", "25 %"]);
    // Half-way through the recording, damping and drift change.
    await expect(page.locator(".nova-value").nth(4)).toHaveText("2.50 kHz", { timeout: 6_000 });
    await expect(page.getByTestId("signal-rate")).not.toHaveText("0 frames/s", { timeout: 5_000 });
    expectNoErrors(errors);
  });

  test("echoes appear in the scene", async ({ page }) => {
    await page.goto("/");
    await expect.poll(() => litFraction(page, ".scene"), { timeout: 10_000 }).toBeGreaterThan(0.005);
  });

  test("typed values use the parameter units", async ({ page }) => {
    await page.goto("/?replay=none");
    await page.getByRole("button", { name: "Parameters", exact: true }).click();
    // The panel's rows: the knobs elsewhere in the editor carry the same `data-param`.
    const panel = page.getByRole("group", { name: "Parameters" });
    const time = panel.locator("[data-param=time]");
    await time.getByRole("button").click();
    await time.getByRole("textbox").fill("1.5 s");
    await page.keyboard.press("Enter");
    await expect(time.getByRole("button")).toHaveText("1.50 s");
    const damping = panel.locator("[data-param=damping]");
    await damping.getByRole("button").click();
    await damping.getByRole("textbox").fill("3k");
    await page.keyboard.press("Enter");
    await expect(damping.getByRole("button")).toHaveText("3.00 kHz");
  });

  test("the client stays out of React state for audio frames", async ({ page }) => {
    await page.goto("/");
    // The client is created after the recording has loaded.
    await page.waitForFunction(() => window.__nova?.store.getState().ready === true);
    const frames = await page.evaluate(async () => {
      const client = window.__nova;
      const before = client?.signals.get("output.spectrum").framesReceived ?? 0;
      await new Promise((resolve) => setTimeout(resolve, 1000));
      const buffer = client?.signals.get("output.spectrum");
      return { received: (buffer?.framesReceived ?? 0) - before, bins: buffer?.data.length ?? 0 };
    });
    expect(frames.received).toBeGreaterThan(30);
    expect(frames.bins).toBe(256);
  });
});
