import { expect, test } from "@playwright/test";

import { dragUp, expectNoErrors, watchConsole } from "./helpers";

test.describe("Nova Drive's image skin in browser mode", () => {
  test("appears whole with every image loaded from the bundle", async ({ page }) => {
    const errors = watchConsole(page);
    const external: string[] = [];
    page.on("request", (request) => {
      const url = new URL(request.url());
      if (url.hostname !== "127.0.0.1" && url.protocol !== "data:") external.push(request.url());
    });
    await page.setViewportSize({ width: 480, height: 300 });
    await page.goto("/");
    await expect(page.locator(".nova-skin")).toHaveAttribute("data-ready", "true");
    await expect(page.locator(".nova-skin-design")).toHaveAttribute("data-scale", "1.0000");
    // The background and every strip decoded (a broken image has no natural size).
    const broken = await page.evaluate(async () => {
      const urls = [...document.querySelectorAll<HTMLElement>(".nova-skin *")].flatMap((element) => {
        const image = getComputedStyle(element).backgroundImage;
        const found = [...image.matchAll(/url\("([^"]+)"\)/g)].map((match) => match[1]!);
        return element instanceof HTMLImageElement ? [element.src, ...found] : found;
      });
      const results = await Promise.all(
        [...new Set(urls)].map(
          (url) =>
            new Promise<string | null>((resolve) => {
              const image = new Image();
              image.onload = () => resolve(image.naturalWidth > 0 ? null : url);
              image.onerror = () => resolve(url);
              image.src = url;
            }),
        ),
      );
      return results.filter(Boolean);
    });
    expect(broken).toEqual([]);
    expect(external).toEqual([]);
    expectNoErrors(errors);
  });

  test("scales the design with the window and switches to the 2x images", async ({ page }) => {
    await page.setViewportSize({ width: 960, height: 600 });
    await page.goto("/");
    await expect(page.locator(".nova-skin-design")).toHaveAttribute("data-scale", "2.0000");
    const knob = page.locator("[data-knob=drive]");
    await expect(knob).toHaveCSS("background-image", /knob-large@2x/);
    const box = await knob.boundingBox();
    expect(box?.width).toBeCloseTo(224, 0);
    // A window of another shape letterboxes the design, centred, rather than stretching it.
    await page.setViewportSize({ width: 960, height: 300 });
    await expect(page.locator(".nova-skin-design")).toHaveAttribute("data-scale", "1.0000");
    const design = await page.locator(".nova-skin-design").boundingBox();
    expect(design?.x).toBeCloseTo(240, 0);
  });

  test("filmstrip knobs, the fader and the sprite switches edit their parameters", async ({ page }) => {
    await page.setViewportSize({ width: 720, height: 450 });
    await page.goto("/");
    await page.waitForFunction(() => window.__nova?.store.getState().ready === true);
    const drive = page.locator("[data-knob=drive]");
    const value = page.locator("[data-param-value=drive]");
    await expect(value).toHaveText("12.0 dB");
    const frame = await drive.getAttribute("data-frame");
    await dragUp(page, "[data-knob=drive]", 60);
    await expect(value).not.toHaveText("12.0 dB");
    expect(await drive.getAttribute("data-frame")).not.toBe(frame);
    await drive.dblclick();
    await expect(value).toHaveText("12.0 dB");

    const mode = page.getByRole("button", { name: /^Mode: / });
    await expect(mode).toHaveAccessibleName("Mode: Soft");
    await mode.click();
    await expect(mode).toHaveAccessibleName("Mode: Hard");
    await expect(mode).toHaveAttribute("data-frame", "1");

    const bypass = page.getByRole("switch", { name: "Bypass" });
    await bypass.click();
    await expect(bypass).toHaveAttribute("aria-checked", "true");

    await dragUp(page, "[data-param=mix]", -45);
    await expect(page.locator("[data-param-value=mix]")).not.toHaveText("100 %");
    await expect(page.getByRole("slider", { name: "Tone" })).toHaveAttribute("aria-valuetext", /Hz/);
  });

  test("the meter strip follows the output level", async ({ page }) => {
    await page.goto("/");
    await expect
      .poll(async () => Number(await page.locator(".nova-image-meter").getAttribute("data-frame")), { timeout: 5_000 })
      .toBeGreaterThan(0);
  });
});
