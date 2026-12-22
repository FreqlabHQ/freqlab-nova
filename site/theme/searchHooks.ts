// The search box finds API items too: Rust items from rustdoc's pages and TypeScript items
// from TypeDoc's, each linking to its reference entry. Rspress calls `onSearch` after its
// own search of the docs and shows what it returns in a tab of its own.
//
// The entries are built with the API pages (scripts/api-search.mjs has the format) and
// fetched from the site on the first search, so a reader who never searches never loads
// them. Without the API pages (a `pnpm dev` without `pnpm assets api`) there is no tab.
import { withBase } from "@rspress/core/runtime";
import type { DefaultMatchResult, DefaultMatchResultItem, OnSearch } from "@rspress/core/theme";

type Row = [name: string, kind: string, container: number, summary: string, href: string];
type Entries = { containers: [path: string, page: string][]; items: Row[] };

type Item = { name: string; kind: string; path: string; summary: string; link: string; member: boolean };

const SOURCES = [
  { label: "Rust API", root: "/api/rust/", separator: "::" },
  { label: "TypeScript API", root: "/api/ts/", separator: "." },
] as const;

// The most results the tab lists.
const LIMIT = 30;

const load = async ({ root, separator }: (typeof SOURCES)[number]): Promise<Item[]> => {
  const response = await fetch(withBase(`${root}search-entries.json`));
  if (!response.ok) return [];
  const { containers, items } = (await response.json()) as Entries;
  return items.map(([name, kind, container, summary, href]) => {
    const [path, page] = containers[container] ?? ["", ""];
    return {
      name,
      kind,
      path: path ? `${path}${separator}${name}` : name,
      summary,
      link: `${root}${href.startsWith("#") ? page : ""}${href}`,
      member: href.startsWith("#"),
    };
  });
};

let entries: Promise<{ label: string; items: Item[] }[]> | undefined;

const loadAll = () =>
  (entries ??= Promise.all(
    SOURCES.map(async (source) => ({
      label: source.label,
      items: await load(source).catch((error: unknown) => {
        console.warn(`API search entries (${source.root}) didn't load:`, error);
        return [];
      }),
    })),
  ));

// Lower is better: the name itself, then names starting with the query, then names
// containing it, then paths containing it (`Graph::add_node`, `nova-react.useParam`).
const score = (item: Item, query: string): number | undefined => {
  const name = item.name.toLowerCase();
  let rank: number;
  if (name === query) rank = 0;
  else if (name.startsWith(query)) rank = 1;
  else if (name.includes(query)) rank = 2;
  else if (item.path.toLowerCase().includes(query)) rank = 3;
  else return undefined;
  // Types, functions and modules before the methods and fields on them.
  return rank * 2 + (item.member ? 1 : 0);
};

const byteLength = (text: string) => new TextEncoder().encode(text).length;

// The link as a path relative to the current page. Rspress treats a link from the site
// root as one of its own routes and drops its `.html` (the site has clean URLs), which
// the API pages, plain files in public/api/, need; a relative link it leaves as it is.
const fromHere = (link: string) => {
  const target = withBase(link).split("/");
  const here = window.location.pathname.split("/").slice(0, -1);
  let shared = 0;
  while (shared < here.length && here[shared] === target[shared]) shared++;
  const up = here.length - shared;
  return `${up === 0 ? "./" : "../".repeat(up)}${target.slice(shared).join("/")}`;
};

const result = (label: string, item: Item, query: string): DefaultMatchResultItem => {
  const statement = `${item.kind} ${item.path}${item.summary ? ` — ${item.summary}` : ""}`;
  const lower = statement.toLowerCase();
  // The name's occurrence in the path, else the first anywhere.
  const nameStart = item.kind.length + 1 + item.path.length - item.name.length;
  const at = lower.indexOf(query, nameStart) === nameStart ? nameStart : lower.indexOf(query);
  return {
    type: "content",
    title: label,
    header: item.path,
    statement,
    link: fromHere(item.link),
    query,
    highlightInfoList: at < 0 ? [] : [{ start: at, length: byteLength(query) }],
  };
};

export const onSearch: OnSearch = async (query) => {
  const wanted = query.trim().toLowerCase();
  if (!wanted) return [];
  const found: { item: Item; label: string; rank: number }[] = [];
  for (const { label, items } of await loadAll()) {
    for (const item of items) {
      const rank = score(item, wanted);
      if (rank !== undefined) found.push({ item, label, rank });
    }
  }
  if (found.length === 0) return [];
  found.sort(
    (a, b) => a.rank - b.rank || a.item.path.length - b.item.path.length || a.item.path.localeCompare(b.item.path),
  );
  return [
    {
      group: "API reference",
      // Rspress's own list, so the arrow keys and Enter work as in the docs tab. Its
      // RenderType is a const enum the package exports as a type only.
      renderType: "default" as DefaultMatchResult["renderType"],
      result: found.slice(0, LIMIT).map(({ item, label }) => result(label, item, wanted)),
    },
  ];
};
