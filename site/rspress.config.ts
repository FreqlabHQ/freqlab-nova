import { createHash } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { defineConfig } from "@rspress/core";
import type { NavItem, Sidebar } from "@rspress/core";
import { expandInclude, INCLUDE } from "./config/docs-include.mjs";
import { EXAMPLES } from "./config/examples.mjs";
import { REPOSITORY, editFile, repoFile } from "./config/pages.mjs";

// A hash of every docs/*.md file, for the build cache's key (below).
const docsDigest = () => {
  const docs = new URL("../docs/", import.meta.url);
  const hash = createHash("sha256");
  for (const name of readdirSync(docs)
    .filter((file) => file.endsWith(".md"))
    .sort()) {
    hash.update(name).update(readFileSync(new URL(name, docs)));
  }
  return hash.digest("hex");
};

const theme = (path: string) => new URL(`../packages/nova-theme/${path}`, import.meta.url);
const svgData = (path: string) => `data:image/svg+xml,${encodeURIComponent(readFileSync(theme(path), "utf8"))}`;

// Rspress's GitHub mark, with a name for screen readers (its own icon link has none).
const GITHUB_ICON = `<svg role="img" aria-label="Freqlab Nova on GitHub" viewBox="0 0 24 24" width="20" height="20"><path fill="currentColor" d="M12 .297c-6.63 0-12 5.373-12 12c0 5.303 3.438 9.8 8.205 11.385c.6.113.82-.258.82-.577c0-.285-.01-1.04-.015-2.04c-3.338.724-4.042-1.61-4.042-1.61C4.422 18.07 3.633 17.7 3.633 17.7c-1.087-.744.084-.729.084-.729c1.205.084 1.838 1.236 1.838 1.236c1.07 1.835 2.809 1.305 3.495.998c.108-.776.417-1.305.76-1.605c-2.665-.3-5.466-1.332-5.466-5.93c0-1.31.465-2.38 1.235-3.22c-.135-.303-.54-1.523.105-3.176c0 0 1.005-.322 3.3 1.23c.96-.267 1.98-.399 3-.405c1.02.006 2.04.138 3 .405c2.28-1.552 3.285-1.23 3.285-1.23c.645 1.653.24 2.873.12 3.176c.765.84 1.23 1.91 1.23 3.22c0 4.61-2.805 5.625-5.475 5.92c.42.36.81 1.096.81 2.22c0 1.606-.015 2.896-.015 3.286c0 .315.21.69.825.57C20.565 22.092 24 17.592 24 12.297c0-6.627-5.373-12-12-12"/></svg>`;

const sidebar: Sidebar = {
  "/": [
    {
      text: "Getting started",
      collapsible: false,
      items: [
        { text: "Install and a first plugin", link: "/start/setup" },
        { text: "Cookbook", link: "/guides/cookbook" },
      ],
    },
    {
      text: "Reference",
      collapsible: false,
      items: [
        { text: "plugin.toml", link: "/reference/plugin-toml" },
        { text: "The nova command", link: "/reference/cli" },
        { text: "Crates and features", link: "/reference/modules" },
        { text: "API documentation", link: "/reference/api" },
      ],
    },
    {
      text: "Examples",
      collapsible: false,
      items: [
        { text: "All examples", link: "/examples/" },
        ...EXAMPLES.filter((example) => example.demo).map((example) => ({
          text: example.name,
          link: `/examples/${example.slug}`,
        })),
      ],
    },
  ],
};

const nav: NavItem[] = [
  { text: "Guide", link: "/start/setup", activeMatch: "^/(start|guides)/" },
  { text: "Reference", link: "/reference/plugin-toml", activeMatch: "^/reference/" },
  { text: "Examples", link: "/examples/", activeMatch: "^/examples/" },
];

// Where the site is served from: "/" by default, or a sub-path (NOVA_SITE_BASE=/nova/)
// for a host that serves it under one.
const base = process.env.NOVA_SITE_BASE ?? "/";

// The live demos and API docs are separate static pages in public/, not Rspress routes.
const outsideRoutes = (url: string) => /^\/(demos|api)\//.test(url);

export default defineConfig({
  root: "pages",
  outDir: "dist",
  base,
  title: "Freqlab Nova",
  description: "A Rust audio plugin framework: CLAP, VST3, AU, AUv3, AAX and the web, with web or native editors.",
  lang: "en",
  logo: { light: svgData("glyph-oxblood.svg"), dark: svgData("glyph-oxblood-dark.svg") },
  logoText: "Freqlab Nova",
  head: [
    ["link", { rel: "icon", type: "image/svg+xml", href: svgData("glyph-oxblood.svg") }],
    ["meta", { name: "theme-color", content: "#d2d1cb", media: "(prefers-color-scheme: light)" }],
    ["meta", { name: "theme-color", content: "#191f29", media: "(prefers-color-scheme: dark)" }],
  ],
  route: {
    extensions: [".md", ".mdx"],
    cleanUrls: true,
  },
  // docs/ files are rendered in place by their pages (config/docs-include.mjs). Rspress
  // types `replace` as a string; it is passed to String.prototype.replace, which also
  // takes a function, and a function is what an include needs.
  replaceRules: [{ search: INCLUDE, replace: expandInclude as unknown as string }],
  markdown: {
    link: { checkDeadLinks: { excludes: outsideRoutes }, checkAnchors: { excludes: outsideRoutes } },
  },
  // Local search (FlexSearch, built into the site), with the Rust and TypeScript API items
  // in a tab of their own (theme/searchHooks.ts). No AI-agent tool registration, no
  // llms.txt: the site is for people reading the docs.
  search: { codeBlocks: true, searchHooks: fileURLToPath(new URL("./theme/searchHooks.ts", import.meta.url)) },
  webMcp: false,
  llms: false,
  // No site origin to build a sitemap for.
  sitemap: false,
  i18nSource: (source) => ({
    ...source,
    outlineTitle: { ...source.outlineTitle, en: "On this page" },
    prevPageText: { ...source.prevPageText, en: "Previous" },
    nextPageText: { ...source.nextPageText, en: "Next" },
    editLinkText: { ...source.editLinkText, en: "Edit this page" },
  }),
  themeConfig: {
    nav,
    sidebar,
    socialLinks: [{ icon: { svg: GITHUB_ICON }, mode: "link", content: REPOSITORY }],
    // Pages that include a docs/ file name it in `source`; theme/EditLink.tsx links to
    // that file instead of the page.
    editLink: { docRepoBaseUrl: editFile("site/pages/") },
    footer: {
      message: `Code under MIT or Apache-2.0 (<a href="${repoFile("NOTICE")}">notices</a>). Archivo, Familjen Grotesk and Chivo Mono under the <a href="${base}fonts/OFL.txt">SIL Open Font License 1.1</a>. Copyright 2026 Freqlab.`,
    },
    enableScrollToTop: true,
  },
  builderConfig: {
    // site/public/, where scripts/build-assets.mjs puts the demos and API docs (Rspress
    // would look in pages/public/).
    server: { publicDir: { name: fileURLToPath(new URL("./public", import.meta.url)) } },
    // Rspress's build cache keys on neither `base` nor the docs/ files the pages include:
    // a build after one with another NOVA_SITE_BASE would reuse its links, and one after a
    // docs/ change would keep the old search index's file name in the client bundle (the
    // search then fetches a file that isn't there).
    performance: { buildCache: { cacheDigest: [base, docsDigest()] } },
    // The fonts' licence travels with them (OFL 1.1 asks for that); the footer links it.
    output: { copy: [{ from: fileURLToPath(theme("fonts/OFL.txt")), to: "fonts/OFL.txt" }] },
    tools: {
      rspack: (config: { module?: { rules?: unknown[] } }) => {
        config.module ??= {};
        config.module.rules ??= [];
        config.module.rules.push({
          test: /\.mdx?$/,
          include: [fileURLToPath(new URL("./pages", import.meta.url))],
          enforce: "pre",
          use: [{ loader: fileURLToPath(new URL("./config/include-loader.mjs", import.meta.url)) }],
        });
      },
    },
  },
});
