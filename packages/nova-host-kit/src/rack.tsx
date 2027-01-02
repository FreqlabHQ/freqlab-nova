// The rack's own chrome: the slim strip above the hosted editor, the drawers that cover it,
// what the editor area shows when the editor isn't embedded, and the default app.
import { reportFailure } from "@freqlab/nova-core";
import { type ReactNode, type RefObject, useCallback, useEffect, useId, useRef, useState } from "react";
import { useShallow } from "zustand/react/shallow";

import { PluginBrowser } from "./browser";
import { type AddToChain, ChainView } from "./chain";
import { useRack, useRackFailure, useRackInfo, useRackStatus } from "./context";
import {
  BypassIcon,
  ChainIcon,
  CloseIcon,
  DiagnosticsIcon,
  MacrosIcon,
  PresetsIcon,
  ReloadIcon,
  RoutingIcon,
  SettingsIcon,
} from "./icons";
import { RackMenu } from "./menu";
import { BuildChanges, DiagnosticsPanel, MacroMapper, RoutingMatrix } from "./panels";
import { PresetBrowser } from "./presets";
import type { CatalogQuery, ChainPosition, Kind, LatencyMode, RackInfo, RackStatus, SlotRole } from "./types";

/** The fixed latency budgets the settings offer. */
const FIXED_BUDGETS = [256, 512, 1024, 2048];

/** Follow or Stay, while the slot is in standby or a source offers another identity. Small
 * enough for the strip (the hosted editor covers the area below it). */
export function SourceActions() {
  const { run } = useRack();
  const source = useRackStatus(useShallow((status) => (status ? { state: status.state, offer: status.offer } : null)));
  if (!source || (source.state !== "standby" && !source.offer)) return null;
  const { state, offer } = source;
  return (
    <span className="nhk-source-actions" role="group" aria-label="Source">
      {offer && state !== "standby" ? (
        <span className="nhk-muted">
          {offer.source} offers {offer.identity}
        </span>
      ) : null}
      <button
        type="button"
        className="nhk-button nhk-primary"
        title={offer ? `Follow to ${offer.identity}` : "Keep waiting for the source"}
        onClick={() => void run((client) => client.follow())}
      >
        Follow
      </button>
      <button
        type="button"
        className="nhk-button"
        title="Keep playing this build"
        onClick={() => void run((client) => client.stay())}
      >
        Stay
      </button>
    </span>
  );
}

/** The drawers `RackApp` opens over the hosted editor. */
export type DrawerName =
  "browser" | "presets" | "changes" | "routing" | "macros" | "diagnostics" | "settings" | "chain";

/** What the strip shows of the status: the selected slot and the rack's settings, without
 * the scan, the editor's window, the chain, the menu and MIDI learn, which change without
 * the strip changing. */
type StripStatus = Omit<
  RackStatus,
  "scan" | "editor" | "topology" | "slots" | "chainError" | "menu" | "learning" | "midi"
>;

function stripStatus(status: RackStatus | null): StripStatus | null {
  if (!status) return null;
  const {
    scan: _scan,
    editor: _editor,
    topology: _topology,
    slots: _slots,
    chainError: _chainError,
    menu: _menu,
    learning: _learning,
    midi: _midi,
    ...rest
  } = status;
  return rest;
}

/** How many slots the chain has; `null` for a rack without a chain. */
function chainLength(status: RackStatus | null): number | null {
  return status?.topology ? (status.slots?.length ?? 0) : null;
}

/** The status light: green running, amber reloading/standby/placeholder/latency pending, red error. */
export function statusLevel(
  status: Pick<
    RackStatus,
    "crash" | "error" | "placeholder" | "state" | "pendingLatency" | "latency" | "plugin" | "loading"
  > | null,
): "ok" | "warn" | "error" | "empty" {
  if (!status) return "empty";
  if (status.crash || status.error) return "error";
  const waiting = status.state === "standby" || status.state === "reloading" || status.loading !== null;
  if (status.placeholder || waiting || status.pendingLatency !== status.latency) return "warn";
  return status.plugin ? "ok" : "empty";
}

/** Why the slot is in standby, in a few words. */
export function standbyText(status: Pick<RackStatus, "standby" | "offer">): string {
  const standby = status.standby;
  if (!standby) return "";
  if (standby.kind !== "moved-on") return `Standby: ${standby.reason}`;
  return status.offer ? `Standby: the source moved to ${status.offer.identity}` : "Standby: the source moved on";
}

function statusText(status: StripStatus | null, failure: string | null): string {
  if (!status) return failure ?? "Connecting…";
  if (failure) return failure;
  if (status.crash) return `Crashed: ${status.crash}`;
  if (status.loading) return `Loading ${status.loading.name}…`;
  if (status.error) return status.error;
  if (status.placeholder) return `Missing: ${status.placeholder.reason}`;
  if (!status.plugin) return "No plugin";
  if (status.state === "standby") return standbyText(status);
  if (status.state === "reloading") return "Reloading…";
  if (status.pendingLatency !== status.latency) {
    return `Latency ${status.pendingLatency} after the host restarts the rack`;
  }
  if (status.watch && status.build) return `Watching build ${status.build}`;
  return "Running";
}

/** Tells the plugin where `button` is while it is shown (see `RackClient.reportBypassBox`). */
function useBypassBox(button: RefObject<HTMLButtonElement | null>) {
  const { client } = useRack();
  useEffect(() => {
    const element = button.current;
    if (!element) return;
    const report = (box: Parameters<typeof client.reportBypassBox>[0]) =>
      void client.reportBypassBox(box).catch((error: unknown) => reportFailure("rack.controls", error));
    let last = "";
    const measure = () => {
      const rect = element.getBoundingClientRect();
      const box = [rect.left, rect.top, rect.width, rect.height].map(Math.round) as [number, number, number, number];
      const key = box.join(",");
      if (key === last) return;
      last = key;
      report(box);
    };
    measure();
    window.addEventListener("resize", measure);
    // The strip's layout also moves the button when its text changes.
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(measure);
    observer?.observe(element.parentElement ?? element);
    return () => {
      window.removeEventListener("resize", measure);
      observer?.disconnect();
      report(null);
    };
  }, [client, button]);
}

/** The strip: plugin name, browser, reload, bypass, diagnostics, the status light; in a
 * rack with a chain, the chain's drawer, with the slot count once there are several. */
export function RackStrip({
  drawer,
  onDrawer,
  badge,
}: {
  drawer: DrawerName | null;
  onDrawer: (drawer: DrawerName | null) => void;
  /** A product's "loaded from" badge, beside the plugin's name. */
  badge?: ReactNode;
}) {
  const { run } = useRack();
  const info = useRackInfo();
  const failure = useRackFailure();
  const status = useRackStatus(useShallow(stripStatus));
  const slots = useRackStatus(chainLength);
  const open = (name: DrawerName) => onDrawer(drawer === name ? null : name);
  const bypass = useRef<HTMLButtonElement>(null);
  useBypassBox(bypass);
  const level = statusLevel(status);
  const text = statusText(status, failure);
  const plugin = status?.plugin;
  const bypassed = status?.bypass ?? false;
  // A product's badge, else the rack's own, else where a plugin that isn't installed came from.
  const source = plugin?.source && plugin.source !== "Installed" ? plugin.source : null;
  const ownBadge = status?.badge ?? source;
  const drawerButton = (name: DrawerName, label: string, glyph: ReactNode) => (
    <button
      type="button"
      className="nhk-icon-button"
      aria-label={label}
      aria-pressed={drawer === name}
      onClick={() => open(name)}
    >
      {glyph}
    </button>
  );
  return (
    <header className="nhk-strip" role="group" aria-label={info?.name ?? "Rack"}>
      <span className={`nhk-light nhk-light-${level}`} role="img" aria-label={`Status: ${level}`} title={text} />
      <button
        type="button"
        className="nhk-title"
        aria-expanded={drawer === "browser"}
        onClick={() => open("browser")}
        title="Choose a plugin"
      >
        <span className="nhk-title-name">{plugin?.name ?? status?.placeholder?.name ?? "No plugin"}</span>
        {plugin ? <span className="nhk-title-meta">{plugin.format}</span> : null}
        <span aria-hidden>▾</span>
      </button>
      {plugin ? (
        <button
          type="button"
          className="nhk-preset-button"
          aria-pressed={drawer === "presets"}
          title="Presets"
          onClick={() => open("presets")}
        >
          <PresetsIcon />
          <span className="nhk-preset-name">{status?.preset ?? "Presets"}</span>
        </button>
      ) : null}
      {badge ?? (ownBadge ? <span className="nhk-badge">{ownBadge}</span> : null)}
      {status?.adapted ? (
        <span
          className="nhk-badge nhk-badge-quiet"
          title="The plug-in took another layout than the rack's: the routing converts between them"
        >
          Adapted
        </span>
      ) : null}
      {info && !info.audio ? (
        <span
          className={`nhk-light nhk-light-notes${status?.notes ? " nhk-light-ok" : ""}`}
          role="img"
          aria-label={status?.notes ? "Notes: playing" : "Notes: quiet"}
          title="Notes and MIDI through the rack"
        />
      ) : null}
      <span className="nhk-strip-status" role="status">
        {text}
      </span>
      <SourceActions />
      {status?.changed ? (
        <button
          type="button"
          className="nhk-button"
          aria-pressed={drawer === "changes"}
          title={`What ${status.changed} changed`}
          onClick={() => open("changes")}
        >
          Changes
        </button>
      ) : null}
      <span className="nhk-strip-actions">
        <button
          type="button"
          className="nhk-icon-button"
          aria-label="Reload"
          title="Reload (keeps its state)"
          disabled={!plugin && !status?.placeholder}
          onClick={() => void run((client) => client.reload())}
        >
          <ReloadIcon />
        </button>
        <button
          type="button"
          ref={bypass}
          className="nhk-icon-button"
          aria-label="Bypass"
          aria-pressed={bypassed}
          title="Bypass the hosted plugin (a product's output policy still applies)"
          onClick={() => void run((client) => client.setBypass(!bypassed))}
        >
          <BypassIcon />
        </button>
        {slots === null ? null : (
          <button
            type="button"
            className="nhk-icon-button nhk-chain-button"
            aria-label={slots > 1 ? `Chain: ${slots} slots` : "Chain"}
            aria-pressed={drawer === "chain"}
            title="The chain: add, order, bypass and mix plugins"
            onClick={() => open("chain")}
          >
            <ChainIcon />
            {slots > 1 ? (
              <span className="nhk-count" aria-hidden>
                {slots}
              </span>
            ) : null}
          </button>
        )}
        {info?.audio === false ? null : drawerButton("routing", "Routing", <RoutingIcon />)}
        {drawerButton("macros", "Macros", <MacrosIcon />)}
        {drawerButton("diagnostics", "Diagnostics", <DiagnosticsIcon />)}
        {drawerButton("settings", "Settings", <SettingsIcon />)}
      </span>
    </header>
  );
}

/**
 * A drawer over the hosted editor (the rack tells the plugin, which then lets the page
 * cover the editor). Opening it moves the keyboard's focus into it, Escape closes it, and
 * closing it gives the focus back to where it came from. It isn't modal: the strip above
 * stays in use while it is open (its buttons switch drawers), so focus isn't kept inside.
 */
export function Drawer({ title, onClose, children }: { title: string; onClose: () => void; children: ReactNode }) {
  const heading = useId();
  const drawer = useRef<HTMLElement>(null);
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => event.key === "Escape" && onClose();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  useEffect(() => {
    const opener = document.activeElement;
    drawer.current?.focus();
    return () => {
      if (opener instanceof HTMLElement && opener.isConnected) opener.focus();
    };
  }, []);
  return (
    <section
      ref={drawer}
      className="nhk-drawer"
      role="dialog"
      aria-modal={false}
      aria-labelledby={heading}
      tabIndex={-1}
    >
      <header className="nhk-drawer-head">
        <h2 id={heading}>{title}</h2>
        <button type="button" className="nhk-icon-button" aria-label="Close" onClick={onClose}>
          <CloseIcon />
        </button>
      </header>
      <div className="nhk-drawer-body">{children}</div>
    </section>
  );
}

const latencyKey = (latency: LatencyMode) => (latency.mode === "fixed" ? `fixed-${latency.samples}` : latency.mode);

function latencyMode(key: string): LatencyMode {
  if (key.startsWith("fixed-")) return { mode: "fixed", samples: Number(key.slice("fixed-".length)) };
  return key === "exact-when-stopped" ? { mode: "exact-when-stopped" } : { mode: "exact" };
}

/**
 * Hot reload, isolation, latency and pinning. `crashTest` adds a button that ends an
 * out-of-process plugin's helper, for trying a product's crash handling: a development
 * rack's tool, off by default.
 */
export function RackSettings({ crashTest = false }: { crashTest?: boolean }) {
  const { run } = useRack();
  const settings = useRackStatus(
    useShallow((status) =>
      status
        ? {
            watch: status.watch,
            watching: status.watching,
            isolation: status.isolation,
            isolationChoice: status.isolationChoice,
            editorWindow: status.editorWindow,
            editorWindowChoice: status.editorWindowChoice,
            latencyMode: status.latencyMode,
            pinned: status.pinned,
            autoFollow: status.autoFollow,
            plugin: status.plugin,
          }
        : null,
    ),
  );
  const [path, setPath] = useState("");
  if (!settings) return null;
  const { plugin } = settings;
  return (
    <div className="nhk-settings">
      <label className="nhk-setting">
        <input
          type="checkbox"
          checked={settings.watch}
          disabled={!plugin}
          onChange={(event) => void run((client) => client.setWatch(event.target.checked))}
        />
        Reload when the plugin's bundle changes{" "}
        {settings.watching ? <span className="nhk-path">({settings.watching})</span> : null}
      </label>
      <form
        className="nhk-setting"
        onSubmit={(event) => {
          event.preventDefault();
          if (path) void run((client) => client.watchBundle(path));
        }}
      >
        <input
          className="nhk-search"
          placeholder="A build to watch (…/My Plugin.clap)"
          aria-label="Bundle to watch"
          value={path}
          onChange={(event) => setPath(event.target.value)}
        />
        <button type="submit" className="nhk-button">
          Watch
        </button>
      </form>
      <label className="nhk-setting">
        <input
          type="checkbox"
          checked={(settings.isolationChoice ? settings.isolation : settings.plugin?.isolation) === "in-process"}
          disabled={!settings.isolationChoice}
          title={settings.isolationChoice ? undefined : "This product decides where this plugin runs"}
          onChange={(event) =>
            void run((client) => client.setIsolation(event.target.checked ? "in-process" : "out-of-process"))
          }
        />
        Run in process (the editor embeds in the rack; a crash takes the DAW down)
      </label>
      <label className="nhk-setting">
        Plugin window
        <select
          aria-label="Plugin window"
          value={settings.editorWindow}
          disabled={settings.isolation === "in-process" || !settings.editorWindowChoice}
          title={
            settings.editorWindowChoice
              ? "Out of process, macOS shows the plugin's editor in a window of its own"
              : "This product decides where plugin windows show"
          }
          onChange={(event) =>
            void run((client) => client.setEditorWindow(event.target.value === "separate" ? "separate" : "attached"))
          }
        >
          <option value="attached">Over the rack, moving with it</option>
          <option value="separate">A window of its own, where you put it</option>
        </select>
      </label>
      <label className="nhk-setting">
        Latency
        <select
          aria-label="Latency"
          value={latencyKey(settings.latencyMode)}
          onChange={(event) => void run((client) => client.setLatency(latencyMode(event.target.value)))}
        >
          <option value="exact">The plugin's, at once (the DAW restarts the rack when it changes)</option>
          <option value="exact-when-stopped">The plugin's, applied when the transport stops</option>
          {FIXED_BUDGETS.map((samples) => (
            <option key={samples} value={`fixed-${samples}`}>
              Fixed {samples} samples (swaps never restart the rack)
            </option>
          ))}
        </select>
      </label>
      <label className="nhk-setting">
        <input
          type="checkbox"
          checked={settings.pinned}
          onChange={(event) => void run((client) => client.setPinned(event.target.checked))}
        />
        Pin this plugin (sources can't switch it)
      </label>
      <label className="nhk-setting">
        <input
          type="checkbox"
          checked={settings.autoFollow}
          disabled={settings.pinned}
          onChange={(event) => void run((client) => client.setAutoFollow(event.target.checked))}
        />
        Follow the source to another project without asking
      </label>
      <div className="nhk-row-actions">
        <button
          type="button"
          className="nhk-button"
          disabled={!plugin}
          onClick={() => void run((client) => client.unload())}
        >
          Unload
        </button>
        {crashTest ? (
          <button
            type="button"
            className="nhk-button"
            disabled={plugin?.isolation !== "out-of-process"}
            onClick={() => void run((client) => client.kill())}
          >
            Crash it (test)
          </button>
        ) : null}
      </div>
    </div>
  );
}

/** What the area below the strip shows when the hosted editor isn't embedded there. */
export function EditorArea() {
  const { run } = useRack();
  const slot = useRackStatus(
    useShallow((status) =>
      status
        ? {
            crash: status.crash,
            lastGood: status.lastGood,
            placeholder: status.placeholder,
            plugin: status.plugin,
            editorError: status.editor?.error ?? null,
            editorWindow: status.editorWindow,
            loading: status.loading,
          }
        : null,
    ),
  );
  if (!slot) return null;
  const { crash, lastGood, placeholder, plugin, editorError, editorWindow, loading } = slot;
  if (loading) {
    return (
      <div className="nhk-area" role="status">
        <span className="nhk-spinner" aria-hidden="true" />
        <h2>Loading {loading.name}…</h2>
        <p className="nhk-muted">
          {loading.background
            ? "It starts in its own process; the DAW goes on, and the current plugin plays until it's in."
            : "It loads in the DAW's process, which waits while it starts."}
          {loading.seconds >= 2 ? ` ${loading.seconds} s` : ""}
        </p>
        <button type="button" className="nhk-button" onClick={() => void run((client) => client.cancelLoad())}>
          Cancel
        </button>
      </div>
    );
  }
  if (crash) {
    return (
      <div className="nhk-area nhk-area-error" role="alert">
        <h2>The plugin crashed</h2>
        <p>{crash}</p>
        <p className="nhk-muted">The DAW is fine: it ran in its own process. Its last state is kept.</p>
        <div className="nhk-row-actions">
          <button
            type="button"
            className="nhk-button nhk-primary"
            onClick={() => void run((client) => client.reload())}
          >
            Reload
          </button>
          {lastGood ? (
            <button type="button" className="nhk-button" onClick={() => void run((client) => client.rollback())}>
              Roll back to {lastGood.version}
            </button>
          ) : null}
        </div>
      </div>
    );
  }
  if (placeholder) {
    return (
      <div className="nhk-area" role="alert">
        <h2>{placeholder.name} isn't available</h2>
        <p>{placeholder.reason}</p>
        <p className="nhk-muted">Its settings are kept and saved with the session until it's back.</p>
        <div className="nhk-row-actions">
          <button
            type="button"
            className="nhk-button nhk-primary"
            onClick={() => void run((client) => client.reload())}
          >
            Try again
          </button>
          <button
            type="button"
            className="nhk-button"
            title="Only a bundle in the plugin folders or one you approved on this machine"
            onClick={() => void run((client) => client.loadPlaceholderPath())}
          >
            Load from its saved file
          </button>
        </div>
      </div>
    );
  }
  if (!plugin) {
    return (
      <div className="nhk-area">
        <h2>No plugin</h2>
        <p className="nhk-muted">Choose one with the plugin name above.</p>
      </div>
    );
  }
  if (plugin.editor === "own") {
    return (
      <div className="nhk-area">
        <h2>{plugin.name}'s editor is in its own window</h2>
        <p className="nhk-muted">
          The plugin opens its editor in a window it makes itself. It closes when the rack's window does.
        </p>
      </div>
    );
  }
  if (plugin.editor === "floating") {
    return (
      <div className="nhk-area">
        <h2>{plugin.name}'s editor is in its own window</h2>
        <p className="nhk-muted">
          {editorWindow === "attached"
            ? "It runs in a separate process, so on macOS its editor is a window of its own, kept over the rack as it moves."
            : "It runs in a separate process, so on macOS its editor is a window of its own, left where you put it."}{" "}
          Settings choose where it goes; run it in process to embed it.
        </p>
        <button
          type="button"
          className="nhk-button nhk-primary"
          onClick={() => void run((client) => client.focusEditor())}
        >
          Show the editor
        </button>
      </div>
    );
  }
  if (!plugin.hasEditor) {
    return (
      <div className="nhk-area">
        <h2>{plugin.name} has no editor</h2>
        <p className="nhk-muted">Map its parameters to macros to control it from the DAW.</p>
      </div>
    );
  }
  if (editorError && plugin.editor === "closed") {
    return (
      <div className="nhk-area nhk-area-error" role="alert">
        <h2>{plugin.name}'s editor didn't open</h2>
        <p>{editorError}</p>
        <p className="nhk-muted">The plugin is still running; only its editor is missing.</p>
        <button
          type="button"
          className="nhk-button nhk-primary"
          onClick={() => void run((client) => client.openEditor())}
        >
          Try again
        </button>
      </div>
    );
  }
  return (
    <div className="nhk-area">
      <button type="button" className="nhk-button" onClick={() => void run((client) => client.openEditor())}>
        Open the editor
      </button>
    </div>
  );
}

const TITLES: Record<DrawerName, string> = {
  browser: "Plugins",
  presets: "Presets",
  changes: "What changed",
  routing: "Routing",
  macros: "Macros",
  diagnostics: "Diagnostics",
  settings: "Settings",
  chain: "Chain",
};

/** What the browser opens on: an instrument rack's on instruments (and, adding a slot
 * after them, on effects), any other rack's on its own kind. */
function browserKinds(kind: RackInfo["kind"] | undefined, adding: SlotRole | null): CatalogQuery {
  if (!kind) return {};
  const kinds: Kind[] = kind === "instrument" && adding === "processor" ? ["effect"] : [kind];
  return { kinds };
}

/** The default rack UI: the strip, the editor area, the drawers and a plugin's context menu.
 * A product replaces any part (`drawers` adds or replaces drawer contents; `badge` fills
 * the strip's slot). Adding to the chain opens the browser for the new slot's plugin, and
 * goes back to the chain once it is picked. */
export function RackApp({
  drawers = {},
  badge,
}: {
  drawers?: Partial<Record<DrawerName, ReactNode>>;
  badge?: ReactNode;
}) {
  const { client } = useRack();
  const kind = useRackInfo()?.kind;
  const [drawer, setDrawer] = useState<DrawerName | null>(null);
  // Where the browser adds a slot, while it is open for that.
  const [adding, setAdding] = useState<{ at: ChainPosition; role: SlotRole } | null>(null);
  // A menu covers the editor as a drawer does: the page can't draw over the hosted editor.
  const menu = useRackStatus((status) => Boolean(status?.menu));
  const covered = drawer !== null || menu;
  useEffect(() => {
    client.setDrawer(covered).catch((error: unknown) => reportFailure("rack.ui.drawer", error));
  }, [client, covered]);
  const show = useCallback((name: DrawerName | null) => {
    setAdding(null);
    setDrawer(name);
  }, []);
  const close = useCallback(() => show(null), [show]);
  const add = useCallback<AddToChain>((at, role) => {
    setAdding({ at, role });
    setDrawer("browser");
  }, []);
  const added = useCallback(() => show("chain"), [show]);
  const content: Record<DrawerName, ReactNode> = {
    // An instrument rack's browser opens on instruments, an effect rack's on effects; the
    // filter can be turned off.
    browser: adding ? (
      <PluginBrowser key="add" at={adding.at} onLoaded={added} initialQuery={browserKinds(kind, adding.role)} />
    ) : (
      <PluginBrowser onLoaded={close} initialQuery={browserKinds(kind, null)} />
    ),
    presets: <PresetBrowser />,
    changes: <BuildChanges />,
    routing: <RoutingMatrix />,
    macros: <MacroMapper />,
    diagnostics: <DiagnosticsPanel />,
    settings: <RackSettings />,
    chain: <ChainView onAdd={add} />,
    ...drawers,
  };
  return (
    <div className="nhk-rack" data-drawer={drawer ?? "none"}>
      <RackStrip drawer={drawer} onDrawer={show} badge={badge} />
      <main className="nhk-main">
        <EditorArea />
        {drawer ? (
          <Drawer title={drawer === "browser" && adding ? "Add a plugin" : TITLES[drawer]} onClose={close}>
            {content[drawer]}
          </Drawer>
        ) : null}
        <RackMenu />
      </main>
    </div>
  );
}
