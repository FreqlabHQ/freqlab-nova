// Browser-mode tests for the examples. Each example's built UI is served with
// `vite preview`; build them first (`cargo xtask build` or `pnpm --filter <gui> build`).
//
// Hosted CI may use software WebGL, so these check behaviour, not GPU performance.
import { defineConfig } from "@playwright/test";

const preview = (gui: string, port: number) => ({
  command: `pnpm --filter ${gui} exec vite preview --host 127.0.0.1 --port ${port} --strictPort`,
  url: `http://127.0.0.1:${port}/`,
  reuseExistingServer: !process.env.CI,
  cwd: "../..",
  timeout: 60_000,
});

// Which servers to start (Playwright starts every server, whichever projects run):
// - NOVA_BROWSER_SUITE unset or "all": the examples' editors, plus the web and WAM
//   projects' `nova web` builds in target/web-tests;
// - "editors": the examples' editors only (no web builds needed);
// - "templates": the template projects only (`node templates/build.mjs` first);
// - "site": the documentation site (`pnpm --filter site build:all` first), its live demos
//   in Firefox and WebKit too;
// - "web-browsers": the web and WAM projects in Firefox and WebKit (`npx playwright install
//   firefox webkit` first);
// - "standalone": the standalone app's settings page, opened from disk (no server).
const suite = process.env.NOVA_BROWSER_SUITE ?? "all";

const editorServers = [
  preview("nova-gain-gui", 4301),
  preview("nova-space-delay-gui", 4302),
  preview("nova-synth-gui", 4303),
  preview("nova-ducker-gui", 4304),
  preview("nova-arp-gui", 4305),
  preview("nova-drive-gui", 4306),
  preview("nova-dev-rack-gui", 4307),
];

const webServers = [
  {
    ...preview("nova-gain-gui", 4310),
    command:
      "pnpm --filter nova-gain-gui exec vite preview --host 127.0.0.1 --port 4310 --strictPort --outDir ../../../target/web-tests",
    url: "http://127.0.0.1:4310/gain/",
  },
  {
    command: "pnpm exec vite --config wam/vite.config.ts --host 127.0.0.1 --port 4320 --strictPort",
    url: "http://127.0.0.1:4320/",
    reuseExistingServer: !process.env.CI,
    cwd: ".",
    timeout: 60_000,
  },
];

const templateServers = [
  {
    command: "node templates/serve.mjs 4330",
    url: "http://127.0.0.1:4330/effect-dom/",
    reuseExistingServer: !process.env.CI,
    cwd: ".",
    timeout: 30_000,
  },
];

const siteServers = [
  {
    command: "pnpm --filter site exec rspress preview --host 127.0.0.1 --port 4340",
    url: "http://127.0.0.1:4340/",
    reuseExistingServer: !process.env.CI,
    cwd: "../..",
    timeout: 30_000,
  },
];

const siteUse = { baseURL: "http://127.0.0.1:4340/", viewport: { width: 1280, height: 800 } };

const SUITE_PROJECTS: Record<string, (name: string) => boolean> = {
  all: (name) => name !== "templates" && !name.startsWith("site") && !/-(firefox|webkit)$/.test(name),
  editors: (name) => !/^(web|wam|templates|site|standalone-settings)\b/.test(name),
  templates: (name) => name === "templates",
  site: (name) => name.startsWith("site"),
  "web-browsers": (name) => /^(web|wam)-(firefox|webkit)$/.test(name),
  standalone: (name) => name === "standalone-settings",
};

const servers = {
  all: [...editorServers, ...webServers],
  editors: editorServers,
  templates: templateServers,
  site: siteServers,
  "web-browsers": webServers,
  standalone: [],
}[suite];
if (!servers)
  throw new Error(`NOVA_BROWSER_SUITE=${suite}: use all, editors, templates, site, web-browsers or standalone`);

export default defineConfig({
  testDir: "./specs",
  timeout: 30_000,
  fullyParallel: true,
  reporter: [["list"], ["json", { outputFile: "../../target/browser-tests.json" }]],
  use: {
    viewport: { width: 760, height: 480 },
    // WebGL in headless Chromium (software rendering where there's no GPU).
    launchOptions: { args: ["--use-angle=swiftshader", "--enable-unsafe-swiftshader"] },
  },
  projects: [
    // Each example's editor (the "editors" servers).
    { name: "gain", testMatch: /gain\.spec\.ts/, use: { baseURL: "http://127.0.0.1:4301/" } },
    { name: "space-delay", testMatch: /space-delay\.spec\.ts/, use: { baseURL: "http://127.0.0.1:4302/" } },
    { name: "synth", testMatch: /synth\.spec\.ts/, use: { baseURL: "http://127.0.0.1:4303/" } },
    { name: "ducker", testMatch: /ducker\.spec\.ts/, use: { baseURL: "http://127.0.0.1:4304/" } },
    { name: "arp", testMatch: /arp\.spec\.ts/, use: { baseURL: "http://127.0.0.1:4305/" } },
    { name: "drive", testMatch: /drive\.spec\.ts/, use: { baseURL: "http://127.0.0.1:4306/" } },
    // Nova Dev Rack's editor (an in-memory rack) from its smallest to a very large window.
    { name: "dev-rack", testMatch: /dev-rack\.spec\.ts/, use: { baseURL: "http://127.0.0.1:4307/" } },
    // The keyboard as a host routes it, on Gain's editor.
    { name: "keyboard", testMatch: /keyboard\.spec\.ts/, use: { baseURL: "http://127.0.0.1:4301/" } },
    // Every example at sizes across its [ui] min_size..max_size (absolute URLs).
    { name: "responsive", testMatch: /responsive\.spec\.ts/ },
    // `nova web` builds in target/web-tests (see specs/web.spec.ts).
    { name: "web", testMatch: /web\.spec\.ts/, use: { baseURL: "http://127.0.0.1:4310/" } },
    // A WAM 2.0 host loading Gain's WebAssembly (target/web-tests/gain, as for "web").
    {
      name: "wam",
      testMatch: /wam\.spec\.ts/,
      use: {
        baseURL: "http://127.0.0.1:4320/",
        // A real-time AudioContext without a click.
        launchOptions: { args: ["--autoplay-policy=no-user-gesture-required"] },
      },
    },
    // The web and WAM projects in Firefox and WebKit (NOVA_BROWSER_SUITE=web-browsers).
    ...(["firefox", "webkit"] as const).flatMap((browserName) => [
      {
        name: `web-${browserName}`,
        testMatch: /web\.spec\.ts/,
        use: { baseURL: "http://127.0.0.1:4310/", browserName, launchOptions: {} },
      },
      {
        name: `wam-${browserName}`,
        testMatch: /wam\.spec\.ts/,
        // Firefox starts an AudioContext without a click only with autoplay allowed.
        use: {
          baseURL: "http://127.0.0.1:4320/",
          browserName,
          launchOptions: { firefoxUserPrefs: { "media.autoplay.default": 0 } },
        },
      },
    ]),
    // Projects made from every template (NOVA_BROWSER_SUITE=templates).
    { name: "templates", testMatch: /templates\.spec\.ts/, use: { baseURL: "http://127.0.0.1:4330/" } },
    // The documentation site and its live demos (NOVA_BROWSER_SUITE=site).
    { name: "site", testMatch: /site\.spec\.ts/, use: siteUse },
    // The live demos in Firefox and WebKit too (`npx playwright install firefox webkit`).
    {
      name: "site-firefox",
      testMatch: /site\.spec\.ts/,
      grep: /demo/,
      use: { ...siteUse, browserName: "firefox" as const, launchOptions: {} },
    },
    {
      name: "site-webkit",
      testMatch: /site\.spec\.ts/,
      grep: /demo/,
      use: { ...siteUse, browserName: "webkit" as const, launchOptions: {} },
    },
    // The standalone app's built settings page (crates/nova_standalone/ui/settings.html).
    {
      name: "standalone-settings",
      testMatch: /standalone-settings\.spec\.ts/,
      use: { viewport: { width: 560, height: 720 } },
    },
  ].filter((project) => SUITE_PROJECTS[suite]?.(project.name)),
  webServer: servers,
});
