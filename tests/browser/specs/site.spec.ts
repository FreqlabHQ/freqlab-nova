// The documentation site (site/): pages render without errors, it loads nothing from other
// origins, and the live demos run the examples' DSP. Build it first, with the demos and API
// docs: `pnpm --filter site build:all`, then `NOVA_BROWSER_SUITE=site pnpm test:browser`.
import { expect, test, type Frame, type Page } from "@playwright/test";

// Collects console errors, failed requests and requests to other origins.
const watch = (page: Page) => {
  const problems: string[] = [];
  page.on("console", (message) => {
    if (message.type() === "error") problems.push(`console: ${message.text()}`);
  });
  page.on("pageerror", (error) => problems.push(`page error: ${error.message}`));
  // A request the page cancelled itself isn't a failure: Firefox aborts Rspress's early fetch
  // of the search index (NS_BINDING_ABORTED), and searching still works.
  page.on("requestfailed", (request) => {
    if (!/aborted|cancelled/i.test(request.failure()?.errorText ?? "")) problems.push(`failed: ${request.url()}`);
  });
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (!["127.0.0.1", "localhost"].includes(url.hostname) && !["data:", "blob:"].includes(url.protocol)) {
      problems.push(`other origin: ${request.url()}`);
    }
  });
  page.on("response", (response) => {
    if (response.status() >= 400) problems.push(`${response.status()}: ${response.url()}`);
  });
  return problems;
};

const PAGES: [string, string][] = [
  ["/", "Freqlab Nova"],
  ["/start/setup", "Setup"],
  ["/guides/cookbook", "Cookbook"],
  ["/reference/plugin-toml", "plugin.toml reference"],
  ["/reference/cli", "The nova command"],
  ["/reference/modules", "Modules: what to depend on"],
  ["/reference/api", "API documentation"],
  ["/examples/", "Examples"],
];

for (const [path, heading] of PAGES) {
  test(`${path} renders`, async ({ page }) => {
    const problems = watch(page);
    await page.goto(path);
    const title = path === "/" ? page.locator(".nova-hero__name") : page.locator(".rp-doc h1").first();
    await expect(title).toContainText(heading);
    await page.waitForLoadState("networkidle");
    expect(problems).toEqual([]);
  });
}

test("pages fit a phone's width, in the dark theme too", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.emulateMedia({ colorScheme: "dark" });
  for (const [path] of PAGES) {
    await page.goto(path);
    await expect(page.locator("html")).toHaveClass(/rp-dark/);
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
    expect(overflow, path).toBeLessThanOrEqual(0);
  }
});

test("the keyboard reaches the page past the navigation", async ({ page }) => {
  await page.goto("/start/setup");
  await page.keyboard.press("Tab");
  await expect(page.locator(".nova-skip-link")).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.locator("main")).toBeFocused();
  await page.keyboard.press("Tab");
  // The next stop is inside the page (its first link), not the sidebar.
  expect(await page.evaluate(() => !!document.activeElement?.closest("main"))).toBe(true);
});

test("links between docs/ files become site routes", async ({ page }) => {
  await page.goto("/start/setup");
  // docs/setup.md links `[cli.md](cli.md)`.
  await expect(page.locator('.rp-doc a[href="/reference/cli"]').first()).toBeVisible();
});

test("an included docs/ file is searchable", async ({ page }) => {
  await page.goto("/");
  await page.locator(".rp-search-button").click();
  // "JSON output and error codes" is a heading in docs/cli.md, which /reference/cli includes.
  await page.keyboard.type("JSON output and error codes");
  await expect(page.locator(".rp-search-panel__results a[href*='/reference/cli']").first()).toBeVisible();
});

test("the edit link of an included page edits the docs/ file", async ({ page }) => {
  await page.goto("/reference/cli");
  await expect(page.locator(".rp-edit-link").first()).toHaveAttribute(
    "href",
    "https://github.com/FreqlabHQ/freqlab-nova/edit/main/docs/cli.md",
  );
});

test("the API pages were generated", async ({ page }) => {
  for (const path of ["/api/rust/nova_plugin/index.html", "/api/ts/index.html"]) {
    const response = await page.goto(path);
    expect(response?.status(), path).toBe(200);
  }
});

// The search box finds API items (site/theme/searchHooks.ts) in a tab of their own, and a
// result opens the item's rustdoc or TypeDoc page, from the home page or one further down.
for (const [from, query, link, heading] of [
  ["/guides/cookbook", "GraphProcessor", "/api/rust/nova_graph/struct.GraphProcessor.html", "GraphProcessor"],
  ["/", "useParam", "/api/ts/functions/_freqlab_nova-react.useParam.html", "useParam"],
] as const) {
  test(`the search finds the API item ${query} and opens its page`, async ({ page }) => {
    const problems = watch(page);
    await page.goto(from);
    await page.locator(".rp-search-button").click();
    await page.keyboard.type(query);
    await page.locator(".rp-search-panel__tabs").getByText("API reference", { exact: true }).click();
    // Relative to the page searched from (theme/searchHooks.ts says why).
    const result = page.locator(`.rp-search-panel__results a[href$='${link.slice(1)}']`).first();
    await expect(result).toBeVisible();
    await result.click();
    await expect(page).toHaveURL((url) => url.pathname === link);
    await expect(page.locator("h1").first()).toContainText(heading);
    expect(problems).toEqual([]);
  });
}

const startDemo = async (page: Page, path: string): Promise<Frame> => {
  await page.goto(path);
  const element = page.locator(".nova-demo iframe");
  await expect(element).toBeVisible();
  await element.contentFrame().locator(".nova-web-overlay").click();
  const frame = await (await element.elementHandle()).contentFrame();
  if (!frame) throw new Error(`${path}: the demo frame has no document`);
  await frame.waitForFunction(() => window.__novaEngine?.context.state === "running");
  return frame;
};

test("the synth demo plays a note", async ({ page }) => {
  const problems = watch(page);
  const frame = await startDemo(page, "/examples/synth");
  await frame.evaluate(() => {
    window.__nova!.retainSignal("output.rms");
    window.__nova!.playNote(60, 0.9);
  });
  // Fails at the timeout if the note never reaches the output.
  await frame.waitForFunction(() => (window.__nova!.signals.get("output.rms").data[0] as number) > 0.01, null, {
    timeout: 10_000,
  });
  await frame.evaluate(() => window.__nova!.releaseNote(60));
  expect(problems).toEqual([]);
});

test("the gain demo plays its loop through the DSP", async ({ page }) => {
  const problems = watch(page);
  const frame = await startDemo(page, "/examples/gain");
  await frame.evaluate(() => window.__nova!.retainSignal("output.peak"));
  // The loop starts after the click, once it has loaded; fails at the timeout if it never plays.
  await frame.waitForFunction(() => (window.__nova!.signals.get("output.peak").data[0] as number) > 0.05, null, {
    timeout: 10_000,
  });
  expect(problems).toEqual([]);
});

test("the demo's toolbar is below the editor, not over it", async ({ page }) => {
  for (const width of [1280, 375]) {
    await page.setViewportSize({ width, height: 800 });
    const frame = await startDemo(page, "/examples/synth");
    const { editorBottom, barTop, frameHeight } = await frame.evaluate(() => ({
      editorBottom: document.getElementById("root")!.getBoundingClientRect().bottom,
      barTop: document.querySelector(".nova-web-bar")!.getBoundingClientRect().top,
      frameHeight: window.innerHeight,
    }));
    expect(editorBottom, `${width} px`).toBeLessThanOrEqual(barTop);
    expect(barTop, `${width} px`).toBeLessThan(frameHeight);
  }
});

test("a browser without AudioWorklet gets a message instead of the demo", async ({ page }) => {
  await page.addInitScript(() => {
    // @ts-expect-error: removing the API the demo needs
    delete window.AudioWorkletNode;
  });
  await page.goto("/examples/drive");
  await expect(page.locator(".nova-demo__message")).toContainText("This browser can't run the demo");
  await expect(page.locator(".nova-demo iframe")).toHaveCount(0);
});
