// A TypeDoc plugin (typedoc.json, `plugin`): the TypeScript half of the site search's API
// entries (theme/searchHooks.ts). After rendering, it writes every exported item TypeDoc
// linked, with its kind, package, one-line summary and page, to search-entries.json in
// the output folder (scripts/api-search.mjs has the format).
//
// The links are TypeDoc's own (its router's), so they match the pages it wrote. TypeDoc
// runs through `pnpm dlx`, which this file can't import from, so the kinds are its
// ReflectionKind values, which its JSON output also uses.

import { SEARCH_ENTRIES, writeEntries } from "./api-search.mjs";

// The ReflectionKinds that are searched, and how the search names them.
const KINDS = new Map([
  [2, "module"], // a package's own module is its "package" (kindOf)
  [4, "namespace"],
  [8, "enum"],
  [16, "enum member"],
  [32, "variable"],
  [64, "function"],
  [128, "class"],
  [256, "interface"],
  [512, "constructor"],
  [1024, "property"],
  [2048, "method"],
  [262144, "accessor"],
  [2097152, "type"],
]);

// How the search names a reflection's kind; a React hook is a function whose name says so.
const kindOf = (reflection) => {
  const kind = KINDS.get(reflection.kind);
  // The entry strategy is "packages": a module directly under the project is a package.
  if (kind === "module" && reflection.parent?.kind === 1) return "package";
  return kind === "function" && /^use[A-Z]/.test(reflection.name) ? "hook" : kind;
};

// The comment's first paragraph as text: a function's or method's is on its signature. A
// package with more than one entry file keeps its comment on each entry, not on itself, so
// it takes its `index` entry's; a class's implicit constructor takes the class's.
const summary = (reflection) => {
  const comment =
    reflection.comment ??
    reflection.signatures?.[0]?.comment ??
    reflection.getSignature?.comment ??
    (kindOf(reflection) === "package"
      ? reflection.children?.find((child) => child.name === "index")?.comment
      : kindOf(reflection) === "constructor"
        ? reflection.parent?.comment
        : undefined);
  const text = (comment?.summary ?? [])
    .map((part) => (part.kind === "code" ? part.text.replace(/^`+|`+$/g, "") : part.text))
    .join("");
  return text
    .split(/\n\s*\n/)[0]
    .replace(/\s+/g, " ")
    .trim();
};

// The path an item lives in: its package, then any namespaces, classes or interfaces.
const containerOf = (reflection) => {
  const path = [];
  for (let parent = reflection.parent; parent && parent.kind !== 1; parent = parent.parent) path.unshift(parent.name);
  return path.join(".");
};

export function load(app) {
  app.renderer.on("endRender", (event) => {
    const router = app.renderer.router;
    const entries = [];
    for (const reflection of router.getLinkTargets()) {
      // Declarations only: not the project, signatures, parameters or documents.
      if (reflection.variant !== "declaration" || !KINDS.has(reflection.kind)) continue;
      // Members TypeDoc copied from a base type are documented on the base.
      if (reflection.inheritedFrom) continue;
      entries.push({
        name: reflection.name,
        kind: kindOf(reflection),
        container: containerOf(reflection),
        summary: summary(reflection),
        url: router.getFullUrl(reflection),
      });
    }
    if (!entries.some((entry) => entry.kind === "package") || !entries.some((entry) => entry.kind === "hook")) {
      throw new Error(`${SEARCH_ENTRIES}: no packages or hooks found; has TypeDoc's router changed?`);
    }
    const { count, bytes } = writeEntries(event.outputDirectory, entries, ".");
    app.logger.info(`${SEARCH_ENTRIES}: ${count} entries, ${bytes} bytes`);
  });
}
