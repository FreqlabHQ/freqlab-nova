// The settings page builds to one HTML file, script and styles inlined, at
// ../ui/settings.html, which the Rust side embeds with `include_str!` and loads as
// `FrontendSource::Html`. An HTML page has no origin to fetch a sibling file from, so
// nothing may ship beside it.
import react from "@vitejs/plugin-react";
import { defineConfig, type Plugin } from "vite";

const OUTPUT = "settings.html";
const BANNER =
  "<!-- Generated from crates/nova_standalone/settings-ui; do not edit. Regenerate with: pnpm --filter nova-standalone-settings build -->";

/** Inlines the entry's script and stylesheet into the HTML and emits it as `fileName`. Any
 * other emitted file fails the build, as the page could not load it. */
function singleFile(fileName: string): Plugin {
  return {
    name: "nova-single-file",
    apply: "build",
    enforce: "post",
    generateBundle(_options, bundle) {
      const page = bundle["index.html"];
      if (page?.type !== "asset") this.error("index.html is missing from the bundle");
      let html = String(page.source);
      for (const [name, output] of Object.entries(bundle)) {
        if (name === "index.html") continue;
        const tag = new RegExp(
          `<(script|link)\\b[^>]*\\b(?:src|href)="\\.?/?${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}"[^>]*>(?:</script>)?`,
        );
        const match = tag.exec(html);
        if (!match) this.error(`${name} is not referenced by index.html, so it cannot be inlined`);
        let inline: string;
        if (output.type === "chunk" && match[1] === "script") {
          // `</script` ends an inline script wherever it appears; `<\/` reads the same in JS.
          inline = `<script type="module">${output.code.replace(/<\/script/gi, "<\\/script")}</script>`;
        } else if (output.type === "asset" && name.endsWith(".css")) {
          inline = `<style>${String(output.source).replace(/<\/style/gi, "<\\/style")}</style>`;
        } else {
          this.error(`${name} would ship beside ${fileName}; inline it (raise build.assetsInlineLimit) or drop it`);
        }
        html = html.slice(0, match.index) + inline + html.slice(match.index + match[0].length);
        delete bundle[name];
      }
      delete bundle["index.html"];
      this.emitFile({
        type: "asset",
        fileName,
        source: html.replace(/^<!doctype html>/i, (doctype) => `${doctype}\n${BANNER}`),
      });
    },
  };
}

export default defineConfig({
  plugins: [react({ babel: { plugins: ["babel-plugin-react-compiler"] } }), singleFile(OUTPUT)],
  base: "./",
  server: { host: "127.0.0.1", port: 5180, strictPort: true },
  build: {
    outDir: "../ui",
    // ../ui holds files the Rust side owns; only settings.html is replaced.
    emptyOutDir: false,
    // macOS 12 ships Safari 15's WebKit, the oldest WKWebView Nova targets.
    target: "safari15",
    // Fonts and images become data: URLs inside the stylesheet.
    assetsInlineLimit: () => true,
    // One chunk: there is nothing to preload.
    modulePreload: { polyfill: false },
    cssCodeSplit: false,
  },
});
