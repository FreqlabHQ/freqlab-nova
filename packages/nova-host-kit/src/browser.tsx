// The plugin browser, as parts a product arranges itself (a storefront keeps the list and
// the load button and puts its own details beside them) or as one `<PluginBrowser>`.
import { reportFailure } from "@freqlab/nova-core";
import { type KeyboardEvent, type ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";

import { useCatalog, useRack, useRackStatus } from "./context";
import { useRowWindow } from "./rows";
import type {
  CatalogEntry,
  CatalogFailure,
  CatalogQuery,
  ChainPosition,
  Kind,
  LayoutClass,
  ScanProgress,
} from "./types";

const FORMATS = ["CLAP", "VST3", "AU", "AUv3"];
const KINDS: [Kind, string][] = [
  ["instrument", "Instruments"],
  ["effect", "Effects"],
  ["note-effect", "MIDI"],
];
const LAYOUTS: [LayoutClass, string][] = [
  ["mono", "Mono"],
  ["stereo", "Stereo"],
  ["surround", "Surround"],
];

function toggle<T>(list: T[] | undefined, value: T): T[] {
  const current = list ?? [];
  return current.includes(value) ? current.filter((each) => each !== value) : [...current, value];
}

export function PluginSearch({ query, onChange }: { query: CatalogQuery; onChange: (query: CatalogQuery) => void }) {
  return (
    <input
      className="nhk-search"
      type="search"
      placeholder="Search plugins"
      aria-label="Search plugins"
      value={query.text ?? ""}
      onChange={(event) => onChange({ ...query, text: event.target.value })}
    />
  );
}

function Chip({ on, label, onClick }: { on: boolean; label: string; onClick: () => void }) {
  return (
    <button type="button" className="nhk-chip" aria-pressed={on} onClick={onClick}>
      {label}
    </button>
  );
}

/** Format, kind, layout, vendor, favourites and recent filters. */
export function PluginFilters({
  query,
  vendors,
  onChange,
}: {
  query: CatalogQuery;
  vendors: string[];
  onChange: (query: CatalogQuery) => void;
}) {
  return (
    <div className="nhk-filters" role="group" aria-label="Filters">
      <Chip
        on={Boolean(query.favouritesOnly)}
        label="★ Favourites"
        onClick={() => onChange({ ...query, favouritesOnly: !query.favouritesOnly, recentOnly: false })}
      />
      <Chip
        on={Boolean(query.recentOnly)}
        label="Recent"
        onClick={() => onChange({ ...query, recentOnly: !query.recentOnly, favouritesOnly: false })}
      />
      {KINDS.map(([kind, label]) => (
        <Chip
          key={kind}
          on={Boolean(query.kinds?.includes(kind))}
          label={label}
          onClick={() => onChange({ ...query, kinds: toggle(query.kinds, kind) })}
        />
      ))}
      {FORMATS.map((format) => (
        <Chip
          key={format}
          on={Boolean(query.formats?.includes(format))}
          label={format}
          onClick={() => onChange({ ...query, formats: toggle(query.formats, format) })}
        />
      ))}
      {LAYOUTS.map(([layout, label]) => (
        <Chip
          key={layout}
          on={Boolean(query.layouts?.includes(layout))}
          label={label}
          onClick={() => onChange({ ...query, layouts: toggle(query.layouts, layout) })}
        />
      ))}
      <select
        className="nhk-select"
        aria-label="Vendor"
        value={query.vendor ?? ""}
        onChange={(event) => onChange({ ...query, vendor: event.target.value || null })}
      >
        <option value="">All vendors</option>
        {vendors.map((vendor) => (
          <option key={vendor} value={vendor}>
            {vendor}
          </option>
        ))}
      </select>
    </div>
  );
}

function channels(buses: number[]): string {
  return buses.length ? buses.join("+") : "–";
}

/** What tells one catalog entry from another: the same plugin can come from two sources. */
function entryKey(entry: CatalogEntry): string {
  return `${entry.source}|${entry.identifier}|${entry.path}`;
}

/** Where a key takes the list's focus from `from`, or undefined for a key that doesn't move it. */
function moveTo(key: string, from: number, count: number): number | undefined {
  switch (key) {
    case "ArrowDown":
      return Math.min(count - 1, from + 1);
    case "ArrowUp":
      return Math.max(0, from - 1);
    case "Home":
      return 0;
    case "End":
      return count - 1;
    default:
      return undefined;
  }
}

/**
 * The plugins, one row each. Pointer: click a row to pick it, double-click to load it.
 * Keyboard: the list is one Tab stop; Up, Down, Home and End move through it and pick the
 * row they land on, Space picks the focused row and Enter loads it. Each row's favourite
 * star is a button of its own, in a column beside the list. A long list draws only the
 * rows in view.
 */
export function PluginList({
  entries,
  selected,
  onSelect,
  onLoad,
  renderBadge,
}: {
  entries: CatalogEntry[];
  /** The picked row: `${source}|${identifier}|${path}` of its entry, or `null`. */
  selected: string | null;
  onSelect: (entry: CatalogEntry) => void;
  onLoad?: (entry: CatalogEntry) => void;
  /** Extra content per row (a price, a "trial" tag). Not interactive: a row is one option. */
  renderBadge?: (entry: CatalogEntry) => ReactNode;
}) {
  const { run } = useRack();
  const rows = useRef(new Map<string, HTMLLIElement>());
  const { list, start, end, before, after, reveal } = useRowWindow(entries.length);
  // The row a key moved to, focused once it is drawn (it may have been out of view).
  const toFocus = useRef<string | null>(null);
  useLayoutEffect(() => {
    const row = toFocus.current === null ? undefined : rows.current.get(toFocus.current);
    if (!row) return;
    toFocus.current = null;
    row.focus();
  });
  if (!entries.length) return <p className="nhk-empty">No plugins match.</p>;
  // The row Tab lands on: the picked one, or the first one drawn while none is in view.
  const picked = entries.findIndex((entry) => entryKey(entry) === selected);
  const tabStop = picked >= start && picked < end ? picked : start;
  const drawn = entries.slice(start, end);
  const spacing = { paddingTop: before, paddingBottom: after };
  // Only some of the rows are in the document, so each says where it is in the whole list.
  const partial = drawn.length < entries.length;
  const onKeyDown = (event: KeyboardEvent<HTMLLIElement>, index: number, entry: CatalogEntry) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    if (event.key === "Enter") {
      event.preventDefault();
      onSelect(entry);
      onLoad?.(entry);
      return;
    }
    if (event.key === " ") {
      event.preventDefault();
      onSelect(entry);
      return;
    }
    const to = moveTo(event.key, index, entries.length);
    const target = to === undefined ? undefined : entries[to];
    if (to === undefined || !target) return;
    event.preventDefault();
    onSelect(target);
    toFocus.current = entryKey(target);
    reveal(to);
  };
  return (
    <div className="nhk-list" ref={list}>
      <ul className="nhk-stars" aria-label="Favourites" style={spacing}>
        {drawn.map((entry) => (
          <li key={entryKey(entry)} data-selected={entryKey(entry) === selected || undefined}>
            <button
              type="button"
              className="nhk-star"
              aria-label={entry.favourite ? `Unfavourite ${entry.name}` : `Favourite ${entry.name}`}
              aria-pressed={entry.favourite}
              onClick={() => void run((client) => client.setFavourite(entry.identifier, !entry.favourite))}
            >
              {entry.favourite ? "★" : "☆"}
            </button>
          </li>
        ))}
      </ul>
      <ul className="nhk-options" role="listbox" aria-label="Plugins" style={spacing}>
        {drawn.map((entry, offset) => {
          const index = start + offset;
          const key = entryKey(entry);
          return (
            <li
              key={key}
              ref={(element) => {
                if (element) rows.current.set(key, element);
                else rows.current.delete(key);
              }}
              role="option"
              aria-selected={selected === key}
              aria-setsize={partial ? entries.length : undefined}
              aria-posinset={partial ? index + 1 : undefined}
              tabIndex={index === tabStop ? 0 : -1}
              className="nhk-row"
              data-identifier={entry.identifier}
              onClick={() => onSelect(entry)}
              onDoubleClick={() => onLoad?.(entry)}
              onKeyDown={(event) => onKeyDown(event, index, entry)}
            >
              <span className="nhk-name">{entry.name}</span>
              <span className="nhk-vendor">{entry.vendor}</span>
              <span className="nhk-format">{entry.format}</span>
              <span className="nhk-io" title="Audio channels in → out">
                {channels(entry.inputs)}→{channels(entry.outputs)}
              </span>
              {renderBadge?.(entry)}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/** What the browser knows about one plugin. */
export function PluginDetails({ entry, children }: { entry: CatalogEntry | null; children?: ReactNode }) {
  if (!entry) return <div className="nhk-details nhk-muted">Pick a plugin to see its details.</div>;
  return (
    <section className="nhk-details" aria-label="Plugin details">
      {entry.icon ? <img className="nhk-icon" src={entry.icon} alt="" /> : null}
      <h3>{entry.name}</h3>
      <dl>
        <dt>Vendor</dt>
        <dd>{entry.vendor || "–"}</dd>
        <dt>Format</dt>
        <dd>{entry.format}</dd>
        <dt>Version</dt>
        <dd>{entry.version || "–"}</dd>
        <dt>Kind</dt>
        <dd>{entry.kind}</dd>
        <dt>Audio</dt>
        <dd>
          {channels(entry.inputs)} in, {channels(entry.outputs)} out{entry.midiInput ? ", MIDI in" : ""}
        </dd>
        <dt>From</dt>
        <dd>{entry.source}</dd>
        <dt>File</dt>
        <dd className="nhk-path">{entry.path || "(system)"}</dd>
      </dl>
      {children}
    </section>
  );
}

/** Resolves true when `entry` loaded, or (with `at`) started loading into a new slot there. */
function useLoad(at?: ChainPosition): (entry: CatalogEntry) => Promise<boolean> {
  const { pick } = useRack();
  return (entry) => pick(entry, at);
}

/** Loads the plugin into the rack (swapping out the current one), or with `at` adds it to
 * the chain there. */
export function LoadButton({
  entry,
  label = "Load",
  at,
  onLoaded,
}: {
  entry: CatalogEntry | null;
  label?: string;
  at?: ChainPosition;
  onLoaded?: () => void;
}) {
  const load = useLoad(at);
  return (
    <button
      type="button"
      className="nhk-button nhk-primary"
      disabled={!entry}
      onClick={() => entry && void load(entry).then((loaded) => loaded && onLoaded?.())}
    >
      {label}
    </button>
  );
}

const EVERYTHING: CatalogQuery = {};

/** A plugin file's name without its folders. */
function fileName(path: string): string {
  return path.split(/[\\/]/).pop() ?? path;
}

/** The format a plugin file's extension names. */
function formatOf(path: string): string {
  const extension = path.split(".").pop()?.toLowerCase();
  return extension === "clap" ? "CLAP" : extension === "vst3" ? "VST3" : extension === "appex" ? "AUv3" : "AU";
}

/** The files a scan couldn't list, each on a row: its name, format, what went wrong, and
 * Retry. Opening a row shows the file's path and the whole error. */
function ScanFailures({ failures }: { failures: CatalogFailure[] }) {
  const { run } = useRack();
  const count = failures.length;
  return (
    <details className="nhk-failures">
      <summary>{count === 1 ? "1 plugin couldn't be scanned" : `${count} plugins couldn't be scanned`}</summary>
      <ul>
        {failures.map((failure) => {
          const name = fileName(failure.path).replace(/\.[^.]+$/, "");
          return (
            <li key={failure.path} className="nhk-failure">
              <details>
                <summary>
                  <span className="nhk-failure-name">{name}</span>
                  <span className="nhk-format">{formatOf(failure.path)}</span>
                  <span className="nhk-muted">
                    {failure.summary}
                    {failure.blocked ? " · left out until retried" : ""}
                  </span>
                </summary>
                <div className="nhk-failure-details">
                  <span className="nhk-path">{failure.path}</span>
                  <pre>{failure.error}</pre>
                </div>
              </details>
              <button
                type="button"
                className="nhk-button"
                aria-label={`Retry ${name}`}
                title="Scan it again"
                onClick={() => void run((client) => client.rescan(false, [failure.path]))}
              >
                Retry
              </button>
            </li>
          );
        })}
      </ul>
    </details>
  );
}

/** A file being scanned for at least this long is listed, with how long it has taken and
 * Skip. Quicker ones would come and go too fast to read, moving the browser as they did. */
const SLOW_SCAN_SECONDS = 3;

/** A running scan: a progress bar, Stop, and the files slow to scan, each with Skip. */
function RunningScan({ scan }: { scan: ScanProgress }) {
  const { run } = useRack();
  const counted = scan.total > 0;
  const slow = scan.scanning.filter((file) => file.seconds >= SLOW_SCAN_SECONDS);
  return (
    <div className="nhk-scan-running">
      <div className="nhk-scan-line">
        <progress
          className="nhk-progress"
          aria-label="Scan progress"
          max={counted ? scan.total : undefined}
          value={counted ? scan.done : undefined}
        />
        <span role="status">
          {scan.stopped
            ? "Stopping…"
            : scan.waiting
              ? "Waiting for another instance's scan…"
              : counted
                ? `Scanning ${scan.done} of ${scan.total}`
                : "Looking for plugins…"}
        </span>
        <button
          type="button"
          className="nhk-button"
          disabled={scan.stopped}
          title="Keep what was found; the rest is scanned next time"
          onClick={() => void run((client) => client.stopScan())}
        >
          Stop
        </button>
      </div>
      {slow.length && !scan.stopped ? (
        <ul className="nhk-scanning" aria-label="Slow to scan">
          {slow.map((file) => (
            <li key={file.path}>
              <span className="nhk-path" title={file.path}>
                {fileName(file.path)}
              </span>
              <span className="nhk-muted">{Math.floor(file.seconds)} s</span>
              <button
                type="button"
                className="nhk-button"
                aria-label={`Skip ${fileName(file.path)}`}
                title="Leave it out until you retry it"
                onClick={() => void run((client) => client.skipScan(file.path))}
              >
                Skip
              </button>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

/** Scan progress (Stop, and Skip for each file slow to scan), failures (blocked files
 * with a retry) and rescan buttons. */
export function ScanStatus() {
  const { run } = useRack();
  const scan = useRackStatus((status) => status?.scan);
  // The whole catalog, for its size and its failures. A browser showing the same query
  // beside this shares the request.
  const catalog = useCatalog(EVERYTHING);
  const count = catalog?.entries.length ?? 0;
  return (
    <div className="nhk-scan">
      {scan?.running ? (
        <RunningScan scan={scan} />
      ) : (
        <>
          <span className="nhk-muted">
            {scan?.stopped ? `Scan stopped: ${count} plugins. Rescan to finish.` : `${count} plugins`}
          </span>
          <button type="button" className="nhk-button" onClick={() => void run((client) => client.rescan(false))}>
            Rescan
          </button>
          <button type="button" className="nhk-button" onClick={() => void run((client) => client.rescan(true))}>
            Full rescan
          </button>
        </>
      )}
      {scan?.error ? <span className="nhk-error">{scan.error}</span> : null}
      {catalog?.failures.length ? <ScanFailures failures={catalog.failures} /> : null}
    </div>
  );
}

/** How long the search box is left alone before its text is searched for. */
const SEARCH_DELAY_MS = 150;

/** `value`, once it has stayed the same for `ms`. */
function useSettled<T>(value: T, ms: number): T {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => setSettled(value), ms);
    return () => clearTimeout(timer);
  }, [value, ms]);
  return settled;
}

/** The whole browser: search, filters, list, details and the load button. Opening it scans
 * for plugins installed or updated since the last scan, or for every plugin on a machine
 * never scanned, where it would list only the Audio Units the system knows. With `at`, the
 * plugin picked goes into a new slot there instead of the selected one. */
export function PluginBrowser({
  onLoaded,
  initialQuery = {},
  at,
}: {
  onLoaded?: () => void;
  initialQuery?: CatalogQuery;
  at?: ChainPosition;
}) {
  const { client, refresh } = useRack();
  useEffect(() => {
    // Not `run`, which reloads every panel's data after an action: the list reloads when
    // the scan ends. Refreshing the status shows the scan running at once.
    client
      .rescan(false)
      .then(refresh)
      .catch((error: unknown) => reportFailure("rack.catalog.rescan", error));
  }, [client, refresh]);
  const [query, setQuery] = useState<CatalogQuery>(initialQuery);
  const [selected, setSelected] = useState<CatalogEntry | null>(null);
  // Typing asks the plugin once the text settles, not on every key. No text and the text
  // "" are the same search.
  const text = useSettled(query.text, SEARCH_DELAY_MS) || undefined;
  const catalog = useCatalog({ ...query, text });
  const load = useLoad(at);
  return (
    <div className="nhk-browser">
      <div className="nhk-browser-top">
        <PluginSearch query={query} onChange={setQuery} />
        <ScanStatus />
      </div>
      <PluginFilters query={query} vendors={catalog?.vendors ?? []} onChange={setQuery} />
      <div className="nhk-browser-body">
        <PluginList
          entries={catalog?.entries ?? []}
          selected={selected ? entryKey(selected) : null}
          onSelect={setSelected}
          onLoad={(entry) => void load(entry).then((loaded) => loaded && onLoaded?.())}
        />
        <PluginDetails entry={selected}>
          <LoadButton entry={selected} label={at ? "Add" : "Load"} at={at} onLoaded={onLoaded} />
        </PluginDetails>
      </div>
    </div>
  );
}
