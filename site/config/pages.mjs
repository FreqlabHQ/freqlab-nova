// Which docs/*.md files the site renders, and where. The page files under site/ include
// these files whole (`<!--@include: docs/x.md-->`), so docs/ stays the only copy; this
// table is what links between them are rewritten with (see docs-include.mjs).

export const REPOSITORY = "https://github.com/FreqlabHQ/freqlab-nova";
export const BRANCH = "main";

/** docs/ file → site route. */
export const DOC_ROUTES = {
  "setup.md": "/start/setup",
  "cookbook.md": "/guides/cookbook",
  "plugin-toml.md": "/reference/plugin-toml",
  "cli.md": "/reference/cli",
  "modules.md": "/reference/modules",
};

/** Where a repository file is read on the web. */
export const repoFile = (path) => `${REPOSITORY}/blob/${BRANCH}/${path}`;
/** Where a repository file is edited on the web. */
export const editFile = (path) => `${REPOSITORY}/edit/${BRANCH}/${path}`;
