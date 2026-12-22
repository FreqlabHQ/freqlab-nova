# The Freqlab Nova site

The documentation site, built with Rspress (React and MDX, bundled by Rsbuild). Its guide
and reference pages include the files in `../docs/` as they are: edit those, not the pages
here. Node 22.12 or newer, as for the rest of the repository.

```sh
pnpm --filter site dev          # http://localhost:3000, reloads on changes to site/ and docs/
pnpm --filter site build        # static site in site/dist
pnpm --filter site preview      # serve the build on http://localhost:4340

pnpm --filter site build:all    # the live demos and API docs too, then the site
```

`build:all` runs `scripts/build-assets.mjs` before the site build. It needs the Rust
toolchain with the `wasm32-unknown-unknown` target (`rustup target add
wasm32-unknown-unknown`) and, for the API pages, the vst3sdk submodule (the hosting
crates are documented with VST3 hosting on). It puts into `public/` (git-ignored):

- `demos/<example>/`: `nova web --wam` for each example with a live demo (the list is in
  `config/examples.mjs`); effects get the loop from `scripts/demo-loop.mjs`;
- `api/rust/`: `cargo xtask api-docs`, which documents the public crates (the ones with
  `[package.metadata.docs.rs]`) with the features named there;
- `api/ts/`: TypeDoc for the `@freqlab/nova-*` packages (`typedoc.json`).

Each API folder also gets a `search-entries.json`, the items the search box's "API
reference" tab finds (`theme/searchHooks.ts`): `scripts/api-search-rust.mjs` reads
rustdoc's pages, and the TypeDoc plugin `scripts/typedoc-search.mjs` writes TypeDoc's.

`pnpm --filter site assets demos` or `assets api` rebuilds one half. `NOVA=<path>` uses a
built `nova` binary instead of `cargo run -p nova_cli`; `NOVA_SITE_BASE=/path/` builds the
site for a host that serves it under a sub-path. Without the assets the site still builds;
the demo pages say the demo hasn't been built.

Smoke test (pages render at desktop and phone width, nothing loads from another origin,
search finds included docs and API items, in Chromium; the demos play, and their toolbar
doesn't cover the editor, in Chromium, Firefox and WebKit):

```sh
pnpm --filter site build:all
pnpm --filter nova-browser-tests exec playwright install chromium firefox webkit
NOVA_BROWSER_SUITE=site pnpm test:browser
```

| Where | What |
| --- | --- |
| `pages/index.md` | The home page: hero and feature cards in frontmatter, the status note below |
| `pages/examples/`, `pages/reference/api.mdx` | Pages written for the site (`.mdx` where they use components) |
| Every other page | A frontmatter block (`source:` names the docs/ file, for "Edit this page") and `<!--@include: docs/<file>.md-->` |
| `rspress.config.ts` | Navigation, sidebar, search, footer, the include rule |
| `config/pages.mjs` | Which docs/ file is at which route (used to rewrite docs/'s links) |
| `config/docs-include.mjs`, `config/include-loader.mjs` | Includes: expanding them, rewriting their links, reloading on docs/ changes |
| `theme/` | The Nova palette and fonts over Rspress's default theme; the home page, edit link and demo components; the search's API tab (`searchHooks.ts`) |

An include takes a whole file or one `<!-- #region name -->` of it
(`<!--@include: docs/x.md#name-->`). Paths are relative to the repository root and
must name a file in `docs/`, which is where the site's pages are. The build fails on an
include it can't resolve, and on a link (docs/'s included ones too) to a page or heading
that doesn't exist.
