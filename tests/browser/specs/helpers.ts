import { expect, type Page } from "@playwright/test";
import { PNG } from "pngjs";

/** Collects console errors and page errors, ignoring known-harmless ones. */
export function watchConsole(page: Page): string[] {
  const errors: string[] = [];
  page.on("console", (message) => {
    if (message.type() !== "error") return;
    const text = message.text();
    if (text.includes("favicon")) return;
    errors.push(text);
  });
  page.on("pageerror", (error) => errors.push(String(error)));
  return errors;
}

/** Fraction of pixels in a screenshot that differ from the darkest background colour. */
export async function litFraction(page: Page, selector: string): Promise<number> {
  const png = PNG.sync.read(await page.locator(selector).first().screenshot());
  let lit = 0;
  for (let i = 0; i < png.data.length; i += 4) {
    const brightness = png.data.readUInt8(i) + png.data.readUInt8(i + 1) + png.data.readUInt8(i + 2);
    if (brightness > 90) lit += 1;
  }
  return lit / (png.width * png.height);
}

/** Drags vertically on an element by `pixels` (up is positive). */
export async function dragUp(page: Page, selector: string, pixels: number): Promise<void> {
  const box = await page.locator(selector).first().boundingBox();
  if (!box) throw new Error(`${selector} not visible`);
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x, y - pixels, { steps: 8 });
  await page.mouse.up();
}

export function expectNoErrors(errors: string[]): void {
  expect(errors, errors.join("\n")).toEqual([]);
}
