// Shared checks for the responsive specs: an editor must fit any size between its
// plugin.toml `[ui] min_size` and `max_size` without clipping or overflowing.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { expect, type Page, type TestInfo } from "@playwright/test";

export type Size = { width: number; height: number };

export type UiSizes = { min: Size; size: Size; max: Size };

function pair(toml: string, key: string): Size | undefined {
  const match = new RegExp(`^${key}\\s*=\\s*\\[\\s*(\\d+)\\s*,\\s*(\\d+)\\s*\\]`, "m").exec(toml);
  return match ? { width: Number(match[1]), height: Number(match[2]) } : undefined;
}

/** `[ui] size`, `min_size` and `max_size` from a plugin.toml (relative to the repository root). */
export function uiSizes(pluginToml: string): UiSizes {
  const text = readFileSync(resolve(import.meta.dirname, "../../..", pluginToml), "utf8");
  const ui = text.slice(text.indexOf("[ui]"));
  const section = ui.slice(0, ui.search(/^\[(?!ui\])/m) === -1 ? undefined : ui.search(/^\[(?!ui\])/m));
  const size = pair(section, "size");
  if (!size) throw new Error(`${pluginToml} has no [ui] size`);
  return { size, min: pair(section, "min_size") ?? size, max: pair(section, "max_size") ?? size };
}

/** The sizes worth checking: the corners of the range, the default, and the points between
 * (wide-and-short and narrow-and-tall are where layouts break). */
export function sizesToCheck({ min, size, max }: UiSizes): [string, Size][] {
  const mid = { width: Math.round((min.width + max.width) / 2), height: Math.round((min.height + max.height) / 2) };
  const all: [string, Size][] = [
    ["min", min],
    ["default", size],
    ["mid", mid],
    ["max", max],
    ["wide", { width: max.width, height: min.height }],
    ["tall", { width: min.width, height: max.height }],
  ];
  const seen = new Set<string>();
  return all.filter(([, s]) => {
    const key = `${s.width}x${s.height}`;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

export type LayoutProblem = { kind: string; element: string; detail: string };

/**
 * Elements that spill out of the window, text cut off without an ellipsis, and
 * controls that overlap. Content inside scrolling containers (lists, sheets) is exempt
 * from the window check: scrolling is how a list adapts.
 */
export async function layoutProblems(page: Page): Promise<LayoutProblem[]> {
  return page.evaluate(() => {
    const problems: { kind: string; element: string; detail: string }[] = [];
    const describe = (element: Element) => {
      const id =
        element.getAttribute("data-knob") ?? element.getAttribute("data-param") ?? element.getAttribute("aria-label");
      const classes =
        typeof element.className === "string" ? element.className.trim().split(/\s+/).slice(0, 2).join(".") : "";
      return `${element.tagName.toLowerCase()}${classes ? `.${classes}` : ""}${id ? `[${id}]` : ""}`;
    };
    const visible = (element: Element) => {
      const style = getComputedStyle(element);
      if (style.visibility === "hidden" || style.display === "none") return false;
      const rect = element.getBoundingClientRect();
      return rect.width > 0 && rect.height > 0 && element.closest("[hidden]") === null;
    };
    const scrolls = (element: Element) => {
      for (let node = element.parentElement; node; node = node.parentElement) {
        const style = getComputedStyle(node);
        if (/(auto|scroll)/.test(style.overflowX + style.overflowY) && node !== document.body) return true;
      }
      return false;
    };
    const { innerWidth, innerHeight } = window;
    const scroller = document.scrollingElement ?? document.documentElement;
    if (scroller.scrollWidth > innerWidth + 1) {
      problems.push({
        kind: "page-scroll",
        element: "document",
        detail: `scrollWidth ${scroller.scrollWidth} > ${innerWidth}`,
      });
    }
    for (const element of document.querySelectorAll("#root *")) {
      if (!visible(element) || (element.closest("svg, canvas") !== null && element.tagName.toLowerCase() !== "svg"))
        continue;
      const rect = element.getBoundingClientRect();
      if (
        !scrolls(element) &&
        (rect.right > innerWidth + 1 || rect.bottom > innerHeight + 1 || rect.left < -1 || rect.top < -1)
      ) {
        problems.push({
          kind: "outside-window",
          element: describe(element),
          detail: `${Math.round(rect.left)},${Math.round(rect.top)} ${Math.round(rect.width)}x${Math.round(rect.height)} in ${innerWidth}x${innerHeight}`,
        });
      }
    }
    // Text that doesn't fit its box: fine with an ellipsis, a problem otherwise.
    const textual = document.querySelectorAll(
      "#root button, #root label, #root .nova-label, #root .nova-value, #root .nova-meta, #root .nova-product, #root [role=radio], #root [role=tab], #root h1, #root h2, #root h3",
    );
    for (const element of textual) {
      if (!visible(element) || !(element instanceof HTMLElement) || !element.textContent?.trim()) continue;
      const style = getComputedStyle(element);
      const overflows = element.scrollWidth > element.clientWidth + 1;
      // A value must always be readable in full; labels and names may end in an ellipsis.
      if (overflows && (style.textOverflow !== "ellipsis" || element.matches(".nova-value, [data-nova-value]"))) {
        problems.push({
          kind: "clipped-text",
          element: describe(element),
          detail: `"${element.textContent.trim().slice(0, 30)}" needs ${element.scrollWidth}px, has ${element.clientWidth}px`,
        });
      }
    }
    // Controls must not sit on top of each other, and text must not sit on a control.
    const boxes = (selector: string) =>
      [...document.querySelectorAll(selector)]
        .filter((element) => visible(element) && !scrolls(element))
        .map((element) => ({ element, rect: element.getBoundingClientRect() }));
    const controls = boxes(
      "#root [role=slider], #root [role=switch], #root [role=radio], #root button, #root select, #root input, #root svg[role]",
    );
    const texts = boxes(
      "#root .nova-label, #root .nova-scope-label, #root .nova-meta, #root .nova-product, #root [data-nova-text]",
    );
    const overlaps = (first: { rect: DOMRect }, second: { rect: DOMRect }) =>
      Math.min(first.rect.right, second.rect.right) - Math.max(first.rect.left, second.rect.left) > 2 &&
      Math.min(first.rect.bottom, second.rect.bottom) - Math.max(first.rect.top, second.rect.top) > 2;
    const nested = (first: { element: Element }, second: { element: Element }) =>
      first.element.contains(second.element) || second.element.contains(first.element);
    for (let a = 0; a < controls.length; a += 1) {
      for (let b = a + 1; b < controls.length; b += 1) {
        const [first, second] = [controls[a]!, controls[b]!];
        if (!nested(first, second) && overlaps(first, second)) {
          problems.push({
            kind: "overlap",
            element: describe(first.element),
            detail: `overlaps ${describe(second.element)}`,
          });
        }
      }
    }
    for (const text of texts) {
      for (const control of controls) {
        if (!nested(text, control) && overlaps(text, control)) {
          problems.push({
            kind: "text-on-control",
            element: describe(text.element),
            detail: `on ${describe(control.element)}`,
          });
        }
      }
    }
    // Displays (scopes, scenes, keyboards) keep a usable size rather than collapsing.
    for (const { element, rect } of boxes("#root .nova-scope, #root canvas, #root .nova-keyboard")) {
      if (rect.height < 40 || rect.width < 40) {
        problems.push({
          kind: "squashed",
          element: describe(element),
          detail: `${Math.round(rect.width)}x${Math.round(rect.height)}`,
        });
      }
    }
    return problems;
  });
}

/**
 * Loads `url` at every size in `sizes`, checks the layout and attaches a screenshot of
 * each (test-results, not committed). `prepare` runs after each load (switch a view, wait
 * for data).
 */
export async function checkSizes(
  page: Page,
  testInfo: TestInfo,
  url: string,
  sizes: [string, Size][],
  prepare?: (page: Page) => Promise<void>,
): Promise<void> {
  const failures: string[] = [];
  for (const [name, size] of sizes) {
    await page.setViewportSize(size);
    await page.goto(url);
    await page.locator("#root > *").first().waitFor();
    await prepare?.(page);
    // Fonts load, then two frames pass so the layout they and the container queries give
    // has been rendered before the screenshot and the measuring.
    await page.evaluate(async () => {
      await document.fonts.ready;
      for (let frame = 0; frame < 2; frame += 1) await new Promise(requestAnimationFrame);
    });
    const label = `${name}-${size.width}x${size.height}`;
    await page.screenshot({ path: testInfo.outputPath(`${label}.png`) });
    for (const problem of await layoutProblems(page)) {
      failures.push(`${label}: ${problem.kind} ${problem.element} ${problem.detail}`);
    }
  }
  expect(failures, failures.join("\n")).toEqual([]);
}
