// The keyboard as a host routes it (browser mode emulates the native routing): a knob takes
// its arrow keys only when it has keyboard focus, never after a plain click, and the
// editor-keys chord hands the keyboard to the editor until Escape.
import { expect, test, type Page } from "@playwright/test";

const value = (page: Page) => page.locator(".nova-knob .nova-value");
const hostKeys = (page: Page) => page.evaluate(() => [...(window.__novaHostKeys ?? [])]);

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await page.waitForFunction(() => window.__nova?.store.getState().ready === true);
  await expect(value(page)).toHaveText("0.0 dB");
});

test("a clicked knob leaves its arrow keys with the host", async ({ page }) => {
  await page.locator(".nova-knob-dial").click();
  await expect(page.locator(".nova-knob-dial")).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(value(page)).toHaveText("0.0 dB");
  expect(await hostKeys(page)).toContain("ArrowUp");
});

test("a knob with keyboard focus steps with the arrow keys", async ({ page }) => {
  // Focus without a pointer press, as a screen reader moves it.
  await page.locator(".nova-knob-dial").focus();
  await page.keyboard.press("ArrowUp");
  await expect(value(page)).not.toHaveText("0.0 dB");
  // Space is still the host's.
  await page.keyboard.press("Space");
  expect(await hostKeys(page)).toEqual([" "]);
});

test("editor keys let Tab reach the knob until Escape gives the keyboard back", async ({ page }) => {
  await page.locator(".nova-scope").click();
  await page.keyboard.press("Tab");
  expect(await hostKeys(page), "Tab is the host's in host mode").toContain("Tab");
  await page.keyboard.press("ControlOrMeta+Shift+E");
  await expect.poll(() => page.evaluate(() => window.__nova?.store.getState().editorKeys)).toBe(true);
  for (
    let i = 0;
    i < 8 && !(await page.locator(".nova-knob-dial").evaluate((dial) => dial === document.activeElement));
    i += 1
  ) {
    await page.keyboard.press("Tab");
  }
  await expect(page.locator(".nova-knob-dial")).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(value(page)).not.toHaveText("0.0 dB");
  const stepped = await value(page).textContent();

  await page.keyboard.press("Escape");
  await expect.poll(() => page.evaluate(() => window.__nova?.store.getState().editorKeys)).toBe(false);
  // The knob still has focus, from the keyboard, so its own keys still work...
  await page.keyboard.press("ArrowUp");
  await expect(value(page)).not.toHaveText(stepped ?? "");
  // ...but Tab and everything else are the host's again.
  const before = (await hostKeys(page)).length;
  await page.keyboard.press("Tab");
  await expect(page.locator(".nova-knob-dial")).toBeFocused();
  expect((await hostKeys(page)).length).toBe(before + 1);
});
