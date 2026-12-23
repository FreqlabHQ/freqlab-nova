import { expect, test } from "@playwright/test";

import { dragUp, expectNoErrors, litFraction, watchConsole } from "./helpers";

test.describe("Nova Gain in browser mode", () => {
  test("loads its parameters and draws the scene", async ({ page }) => {
    const errors = watchConsole(page);
    const renderers: string[] = [];
    page.on("console", (message) => {
      if (message.text().startsWith("WebGL renderer:")) renderers.push(message.text());
    });
    await page.goto("/");
    await expect(page.locator(".nova-value")).toHaveText("0.0 dB");
    await expect(page.locator(".brand-version")).toContainText("browser mode");
    await expect(page.locator(".scene canvas")).toBeVisible();
    // Synthetic signals move the spectrum ring: the scene isn't an empty background.
    await expect.poll(() => litFraction(page, ".scene"), { timeout: 10_000 }).toBeGreaterThan(0.01);
    // The test browser renders on SwiftShader: the canvas says so and draws reduced.
    expect(renderers.join("\n")).toMatch(/WebGL renderer: .*SwiftShader.*\(software: drawing reduced\)/);
    // Reduced from the start: antialiasing is fixed when the context is made, and it is
    // the costliest setting on a CPU renderer.
    const antialias = await page
      .locator(".scene canvas")
      .evaluate((canvas: HTMLCanvasElement) => canvas.getContext("webgl2")?.getContextAttributes()?.antialias);
    expect(antialias).toBe(false);
    expectNoErrors(errors);
  });

  test("the knob drags, types and resets with the same text as Rust", async ({ page }) => {
    await page.goto("/");
    await expect(page.locator(".nova-value")).toHaveText("0.0 dB");
    await dragUp(page, ".nova-knob-dial", 40);
    await expect(page.locator(".nova-value")).not.toHaveText("0.0 dB");
    await page.locator(".nova-value").click();
    await page.locator(".nova-value-input").fill("-6");
    await page.keyboard.press("Enter");
    await expect(page.locator(".nova-value")).toHaveText("-6.0 dB");
    await page.locator(".nova-knob-dial").dblclick();
    await expect(page.locator(".nova-value")).toHaveText("0.0 dB");
  });

  test("the parameter panel lists every parameter including bypass", async ({ page }) => {
    await page.goto("/");
    await page.getByRole("button", { name: "Parameters", exact: true }).click();
    const panel = page.getByRole("group", { name: "Parameters" });
    await expect(panel.locator("[data-param]")).toHaveCount(2);
    await panel.getByRole("checkbox", { name: "Bypass" }).check();
    await expect(panel.locator("[data-param=bypass] button")).toHaveText("On");
  });

  test("signals stream and the scene survives a WebGL context loss", async ({ page }) => {
    const errors = watchConsole(page);
    await page.goto("/");
    await page.getByRole("button", { name: "Test", exact: true }).click();
    await expect
      .poll(async () => Number(await page.locator(".nova-stat").first().locator(".nova-stat-value").textContent()), {
        timeout: 10_000,
      })
      // Spectrum frames a second: any steady rate shows the stream; a loaded CI runner
      // manages about 20.
      .toBeGreaterThan(10);
    // Lose the visible scene's context (Chromium doesn't deliver context loss to a hidden
    // canvas, so this runs from the Scene view rather than the Test view's button).
    await page.getByRole("button", { name: "Scene", exact: true }).click();
    // Wait until the un-hidden scene is drawing again: a loss triggered before that is
    // sometimes never delivered.
    await expect.poll(() => litFraction(page, ".scene"), { timeout: 10_000 }).toBeGreaterThan(0.01);
    await page.evaluate(() => {
      const extension = document
        .querySelector<HTMLCanvasElement>(".scene canvas")
        ?.getContext("webgl2")
        ?.getExtension("WEBGL_lose_context");
      extension?.loseContext();
      setTimeout(() => extension?.restoreContext(), 1500);
    });
    await expect(page.locator(".fallback")).toBeVisible();
    await expect(page.locator(".fallback")).toBeHidden({ timeout: 10_000 });
    await expect.poll(() => litFraction(page, ".scene"), { timeout: 10_000 }).toBeGreaterThan(0.01);
    expectNoErrors(errors);
  });

  test("uses the Freqlab theme: light frame, dark scope, brand fonts", async ({ page }) => {
    await page.goto("/");
    // The editor renders after an async start (connecting, the web-build check).
    await page.locator(".nova-scope").waitFor();
    const look = await page.evaluate(async () => {
      await document.fonts.ready;
      const style = (selector: string) => getComputedStyle(document.querySelector(selector) as Element);
      return {
        body: getComputedStyle(document.body).backgroundColor,
        scope: style(".nova-scope").backgroundColor,
        product: style(".nova-product").fontFamily,
        value: style(".nova-value").fontFamily,
        glyph: style(".nova-glyph").fill,
        fonts: [...document.fonts].filter((font) => font.status === "loaded").map((font) => font.family),
      };
    });
    expect(look.body).toBe("rgb(210, 209, 203)");
    expect(look.scope).toBe("rgb(22, 26, 35)");
    expect(look.product).toContain("Archivo");
    expect(look.value).toContain("Chivo Mono");
    expect(look.glyph).toBe("rgb(158, 59, 46)");
    expect(look.fonts).toEqual(expect.arrayContaining(["Archivo", "Chivo Mono"]));
  });
});
