// The Rust half of the site search's API entries (theme/searchHooks.ts): every public item
// rustdoc wrote a page for, and the methods, associated items, fields and variants on those
// pages, each with its kind, path, one-line summary and link.
//
// rustdoc's JSON output is unstable (nightly only), so this reads the HTML pages the site
// already publishes: each module's `sidebar-items.js` names its items, and an item's page
// holds its summary (`<meta name="description">`) and its members' anchors and first
// paragraphs. A page that stops matching fails the build rather than leaving the search
// short (see `check` below).
//
// Usage: writeRustSearchEntries(<rustdoc output folder>) writes search-entries.json into it.

import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { decodeEntities, writeEntries } from "./api-search.mjs";

// Kinds in `sidebar-items.js`, by the file-name prefix of their pages.
const PAGE_KINDS = {
  struct: "struct",
  enum: "enum",
  union: "union",
  trait: "trait",
  traitalias: "traitalias",
  fn: "fn",
  macro: "macro",
  attr: "attr",
  derive: "derive",
  type: "type",
  constant: "constant",
  static: "static",
  primitive: "primitive",
  keyword: "keyword",
};

// Members on an item's page, by anchor prefix.
const MEMBER_KINDS = {
  method: "method",
  tymethod: "method",
  associatedconstant: "associated constant",
  associatedtype: "associated type",
  structfield: "field",
  variant: "variant",
};

// Sections after which a page lists other types' items (trait impls, implementors), not its own.
const FOREIGN_SECTIONS =
  /<h2 id="(trait-implementations|synthetic-implementations|blanket-implementations|implementors|foreign-impls|dyn-compatibility|object-safety)"/;

const readSidebar = (dir) => {
  const file = join(dir, "sidebar-items.js");
  if (!existsSync(file)) return null;
  const match = /^window\.SIDEBAR_ITEMS = (\{.*\});/m.exec(readFileSync(file, "utf8"));
  if (!match) throw new Error(`${file}: not a rustdoc sidebar list`);
  return JSON.parse(match[1]);
};

// The text of an HTML fragment: tags dropped, entities decoded, whitespace collapsed.
const text = (html) =>
  decodeEntities(html.replace(/<[^>]+>/g, ""))
    .replace(/\s+/g, " ")
    .trim();

// `<meta name="description">` holds the first paragraph as Markdown source; the search
// shows it as text.
const markdownText = (source) =>
  decodeEntities(source)
    .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/\[`?([^\]`]*)`?\]/g, "$1")
    .replace(/`/g, "")
    .replace(/\s+/g, " ")
    .trim();

const description = (html) => {
  const match = /<meta name="description" content="([^"]*)">/.exec(html);
  return match ? markdownText(match[1]) : "";
};

// Whether a page is an item's original: rustdoc also writes a page wherever an item is
// re-exported inline (a prelude, a crate re-exported as another's module), and only the
// one in the defining crate links to the source.
const original = (html) => /<a class="src" href=/.test(html);

// The members a page documents itself: up to the first section that lists other items.
const members = (html) => {
  const own = html.split(FOREIGN_SECTIONS)[0];
  const found = [];
  const anchor =
    /<(?:section|span) id="(method|tymethod|associatedconstant|associatedtype|structfield|variant)\.([A-Za-z0-9_]+)"/g;
  const anchors = [...own.matchAll(anchor)];
  anchors.forEach((match, index) => {
    const end = anchors[index + 1]?.index ?? own.length;
    const body = own.slice(match.index, end);
    const docblock = /<div class="docblock">\s*<p>(.*?)<\/p>/s.exec(body);
    found.push({ prefix: match[1], name: match[2], summary: docblock ? text(docblock[1]) : "" });
  });
  return found;
};

// Walks one module: its page, its items' pages and its public submodules.
const walkModule = (root, path, entries) => {
  const dir = join(root, ...path);
  const url = `${path.join("/")}/index.html`;
  const page = readFileSync(join(root, url), "utf8");
  entries.push({
    name: path.at(-1),
    kind: path.length === 1 ? "crate" : "mod",
    container: path.slice(0, -1).join("::"),
    summary: description(page),
    url,
  });
  const sidebar = readSidebar(dir);
  if (!sidebar) return;
  for (const [kind, names] of Object.entries(sidebar)) {
    if (kind === "mod") {
      for (const name of names) walkModule(root, [...path, name], entries);
      continue;
    }
    const pageKind = PAGE_KINDS[kind];
    if (!pageKind) throw new Error(`${dir}: unknown rustdoc item kind \`${kind}\``);
    for (const name of names) {
      const file = `${path.join("/")}/${kind}.${name}.html`;
      const html = readFileSync(join(root, file), "utf8");
      const container = path.join("::");
      const item = { name, kind: pageKind, container, summary: description(html), url: file, original: original(html) };
      entries.push(item);
      for (const member of members(html)) {
        entries.push({
          parent: item,
          name: member.name,
          kind: MEMBER_KINDS[member.prefix],
          container: `${container}::${name}`,
          summary: member.summary,
          url: `${file}#${member.prefix}.${member.name}`,
        });
      }
    }
  }
};

// The crates rustdoc documented, from its crate list (`crates.js`).
const crates = (root) => {
  const source = readFileSync(join(root, "crates.js"), "utf8");
  const match = /^window\.ALL_CRATES = (\[[^\]]*\]);/m.exec(source);
  if (!match) throw new Error(`${root}/crates.js: not a rustdoc crate list`);
  return JSON.parse(match[1]);
};

// Fails if the pages didn't parse the way this file expects: rustdoc's HTML isn't a stable
// interface, and a search that quietly lost its members would look like it works.
const check = (entries) => {
  const kinds = new Set(entries.map((entry) => entry.kind));
  for (const kind of ["crate", "struct", "trait", "fn", "method"]) {
    if (!kinds.has(kind)) throw new Error(`rustdoc search entries: no \`${kind}\` found; has rustdoc's HTML changed?`);
  }
  const summarised = entries.filter((entry) => entry.summary).length;
  if (summarised < entries.length / 2) {
    throw new Error(`rustdoc search entries: only ${summarised} of ${entries.length} have a summary`);
  }
};

// Keeps one entry for an item documented in several places: the original, else the
// shortest path. Copies are told by kind, name and summary (their declarations are
// formatted differently across crates); an item without a summary is never merged.
// Members go with their item.
const dedupe = (entries) => {
  const kept = new Map();
  const key = (entry) => `${entry.kind} ${entry.name} ${entry.summary}`;
  const rank = (entry) => (entry.original ? 0 : 1e6) + entry.container.length;
  for (const entry of entries) {
    if (entry.parent || !entry.summary || entry.original === undefined) continue;
    const current = kept.get(key(entry));
    if (!current || rank(entry) < rank(current)) kept.set(key(entry), entry);
  }
  const dropped = (entry) => entry.original !== undefined && entry.summary && kept.get(key(entry)) !== entry;
  return entries.filter((entry) => !dropped(entry.parent ?? entry));
};

export function writeRustSearchEntries(root) {
  const entries = [];
  for (const crate of crates(root)) walkModule(root, [crate], entries);
  check(entries);
  return writeEntries(root, dedupe(entries), "::");
}
