// What the Rust and TypeScript API search entries share: the file they are written to and
// its format, which theme/searchHooks.ts reads.
//
// <docs root>/search-entries.json is `{ containers, items }`:
//
//   containers  [path, page]: where items live (`nova_graph::Graph`, `@freqlab/nova-react`)
//               and that container's own page, or "" when it has none;
//   items       [name, kind, container, summary, href]: `container` an index into
//               `containers`, `href` relative to the docs root, or `#anchor` on the
//               container's page (a method, field or variant).
//
// The generators hand over `{ name, kind, container, summary, url }` entries; a container
// is one of the entries (by `container::name` or `container/name` path) when it has a page.
import { writeFileSync } from "node:fs";
import { join } from "node:path";

export const SEARCH_ENTRIES = "search-entries.json";

// The longest summary kept, in characters: the search shows one line.
const SUMMARY_LENGTH = 160;

const ENTITIES = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " " };

export const decodeEntities = (source) =>
  source.replace(/&(#x[0-9a-f]+|#[0-9]+|[a-z]+);/gi, (entity, name) => {
    if (name[0] === "#") {
      const code = name[1] === "x" || name[1] === "X" ? parseInt(name.slice(2), 16) : parseInt(name.slice(1), 10);
      return String.fromCodePoint(code);
    }
    return ENTITIES[name.toLowerCase()] ?? entity;
  });

// The first sentence, or the start of a long one cut at a word.
export const oneLine = (summary) => {
  const sentence = /^(.*?[.!?])(\s|$)/.exec(summary)?.[1] ?? summary;
  if (sentence.length <= SUMMARY_LENGTH) return sentence;
  return `${sentence.slice(0, SUMMARY_LENGTH).replace(/\s+\S*$/, "")}…`;
};

// Writes the entries, summaries cut to one line, and returns how many and the file's size.
export function writeEntries(root, entries, separator) {
  const pages = new Map();
  for (const entry of entries) {
    if (!entry.url.includes("#"))
      pages.set(entry.container ? `${entry.container}${separator}${entry.name}` : entry.name, entry.url);
  }
  const containers = [];
  const containerIndex = new Map();
  const items = entries.map(({ name, kind, container, summary, url }) => {
    let index = containerIndex.get(container);
    if (index === undefined) {
      index = containers.push([container, pages.get(container) ?? ""]) - 1;
      containerIndex.set(container, index);
    }
    const page = containers[index][1];
    const href = page && url.startsWith(`${page}#`) ? url.slice(page.length) : url;
    return [name, kind, index, oneLine(summary), href];
  });
  const json = JSON.stringify({ containers, items });
  writeFileSync(join(root, SEARCH_ENTRIES), json);
  return { count: items.length, bytes: Buffer.byteLength(json) };
}
