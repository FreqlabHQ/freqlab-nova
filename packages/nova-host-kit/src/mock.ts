/**
 * An in-memory rack with the client's interface, for a browser (`pnpm dev`), tests and
 * designing a product's own UI.
 *
 * Import it only where no plugin answers (a dynamic `import()` keeps it out of the editor a
 * plugin loads).
 *
 * @module
 */
import type { RackClient } from "./client";
import { chainSlots, heads, locate, withoutSlot, withSlot } from "./topology";
import type {
  BusShape,
  CatalogEntry,
  CatalogQuery,
  MacroInfo,
  MappableParam,
  MatrixInfo,
  MidiBinding,
  PluginPreset,
  MenuItem,
  PopupMenuStatus,
  RackStatus,
  SlotFields,
  SlotId,
  SlotRole,
  SlotStatus,
  Step,
} from "./types";

/** Every hosted plugin's own presets, in the mock. */
const demoPresets: PluginPreset[] = [
  { name: "Init", category: "", creator: "", factory: true, preset: { kind: "program", index: 0 } },
  { name: "Warm Pad", category: "pad", creator: "Freqlab", factory: true, preset: { kind: "program", index: 1 } },
  { name: "Sub Bass", category: "bass", creator: "Freqlab", factory: true, preset: { kind: "program", index: 2 } },
];

const stereo: BusShape = { channels: 2, kind: "stereo", positions: null };

/** The mock rack's buses for its kind, `main` its main buses' layout. */
function mockBuses(kind: "effect" | "instrument" | "note-effect", main: BusShape): [BusShape[], BusShape[]] {
  const aux = (count: number) => Array.from({ length: count }, (_, index) => ({ ...stereo, name: `Aux ${index + 1}` }));
  switch (kind) {
    case "effect":
      return [
        [{ ...main, name: "Input" }, ...[1, 2, 3, 4].map((n) => ({ ...stereo, name: `Sidechain ${n}` }))],
        [{ ...main, name: "Output" }],
      ];
    case "instrument":
      return [[{ ...stereo, name: "Audio In" }], [{ ...main, name: "Output" }, ...aux(31)]];
    case "note-effect":
      return [[], []];
  }
}

const entry = (
  fields: Partial<CatalogEntry> & Pick<CatalogEntry, "id" | "name" | "vendor" | "format" | "kind">,
): CatalogEntry => ({
  identifier: `${fields.format.toLowerCase().replace("auv3", "au")}:${fields.id}`,
  version: "1.0.0",
  path: `/Library/Audio/Plug-Ins/${fields.format}/${fields.name}`,
  inputs: fields.kind === "instrument" ? [] : [2],
  outputs: [2],
  layout: "stereo",
  midiInput: fields.kind !== "effect",
  hasEditor: true,
  favourite: false,
  recent: null,
  source: "Installed",
  icon: null,
  ...fields,
});

/** Plugins for browser mode and tests. */
export const demoCatalog: CatalogEntry[] = [
  entry({ id: "com.freqlab.nova-gain", name: "Nova Gain", vendor: "Freqlab", format: "CLAP", kind: "effect" }),
  entry({
    id: "com.freqlab.nova-synth",
    name: "Nova Synth",
    vendor: "Freqlab",
    format: "CLAP",
    kind: "instrument",
    outputs: [2, 2],
  }),
  entry({ id: "com.freqlab.nova-gain", name: "Nova Gain", vendor: "Freqlab", format: "VST3", kind: "effect" }),
  entry({ id: "aufx:dely:appl", name: "AUDelay", vendor: "Apple", format: "AU", kind: "effect" }),
  entry({
    id: "aumu:Syn3:Demo",
    name: "Tiny Synth",
    vendor: "Demo",
    format: "AUv3",
    kind: "instrument",
    hasEditor: null,
    layout: "unknown",
    outputs: [],
  }),
  entry({ id: "com.surge.xt", name: "Surge XT", vendor: "Surge Synth Team", format: "CLAP", kind: "instrument" }),
  entry({
    id: "com.dragonfly.hall",
    name: "Dragonfly Hall Reverb",
    vendor: "Michael Willis",
    format: "VST3",
    kind: "effect",
  }),
  entry({
    id: "com.example.upmix",
    name: "Upmix 5.1",
    vendor: "Example",
    format: "CLAP",
    kind: "effect",
    outputs: [6],
    layout: "surround",
  }),
  entry({
    id: "com.example.arp",
    name: "Arpeggiator",
    vendor: "Example",
    format: "CLAP",
    kind: "note-effect",
    outputs: [],
    layout: "none",
  }),
];

const idle = {
  running: false,
  done: 0,
  total: 0,
  current: null,
  scanning: [],
  stopped: false,
  waiting: false,
  error: null,
};

function matches(entry: CatalogEntry, query: CatalogQuery): boolean {
  const searched = `${entry.name} ${entry.vendor} ${entry.id} ${entry.format}`.toLowerCase();
  const words = (query.text ?? "").toLowerCase().split(/\s+/).filter(Boolean);
  return (
    words.every((word) => searched.includes(word)) &&
    (!query.formats?.length || query.formats.some((format) => format.toLowerCase() === entry.format.toLowerCase())) &&
    (!query.kinds?.length || query.kinds.includes(entry.kind)) &&
    (!query.vendor || query.vendor.toLowerCase() === entry.vendor.toLowerCase()) &&
    (!query.layouts?.length || query.layouts.includes(entry.layout)) &&
    (!query.favouritesOnly || entry.favourite) &&
    (!query.recentOnly || entry.recent !== null)
  );
}

const unmapped = (index: number) => ({
  name: `Macro ${index + 1}`,
  paramId: null,
  paramName: null,
  present: false,
  flag: null,
});

const mappedTo = (index: number, param: MappableParam) => ({
  name: `${index + 1}: ${param.name}`,
  paramId: param.id,
  paramName: param.name,
  present: true,
  flag: null,
});

/** A context menu as a plugin's parameter would ask for one: the rack's items (map the
 * parameter to a macro, learn a controller for it) and the plugin's. */
export function demoMenu(slot: SlotId): PopupMenuStatus {
  return {
    slot,
    target: { Param: 2 },
    host: [
      { Title: { title: "Tone", enabled: true } },
      {
        Submenu: {
          label: "Map to macro",
          enabled: true,
          items: [0, 1, 2, 3].map((index) => ({
            Entry: { label: `Macro ${index + 1}`, enabled: true, action: MAP_ACTION + index },
          })),
        },
      },
      { Entry: { label: "Learn MIDI controller", enabled: true, action: LEARN_ACTION } },
      { Entry: { label: "Remove mapping", enabled: false, action: UNMAP_ACTION } },
    ],
    plugin: [
      { Entry: { label: "Reset to default", enabled: true, action: 1 } },
      { Check: { label: "Fine adjust", enabled: true, checked: true, action: 2 } },
      "Separator",
      { Entry: { label: "Copy value", enabled: false, action: 3 } },
    ],
  };
}

/** The demo menu's rack actions: map the parameter to macro `n` (`MAP_ACTION + n`), learn
 * a controller for it, unmap it. */
const MAP_ACTION = 0;
const LEARN_ACTION = 1000;
const UNMAP_ACTION = 1001;

/** The rack's items for any parameter (`rack.macros`' `paramMenu`), for `count` macros. */
const paramMenu = (count: number): MenuItem[] => [
  {
    Submenu: {
      label: "Map to Macro",
      enabled: count > 0,
      items: Array.from({ length: count }, (_, index) => ({
        Entry: { label: `Macro ${index + 1}`, enabled: true, action: MAP_ACTION + index },
      })),
    },
  },
  { Entry: { label: "Learn MIDI", enabled: count > 0, action: LEARN_ACTION } },
  { Entry: { label: "Remove Mapping", enabled: true, action: UNMAP_ACTION } },
];

/** An empty slot's fields. */
const emptySlot = (): SlotFields => ({
  state: "empty",
  lastGood: null,
  stateOutcome: { kind: "fresh" },
  changed: null,
  standby: null,
  offer: null,
  bound: null,
  autoFollow: false,
  plugin: null,
  placeholder: null,
  crash: null,
  error: null,
  watch: false,
  watching: null,
  build: null,
  pinned: false,
  isolation: "out-of-process",
  isolationChoice: true,
  adapted: false,
  loading: null,
  preset: null,
});

/** The selected slot's fields, as the status repeats them. */
const slotFieldsOf = (status: RackStatus): SlotFields => ({
  state: status.state,
  lastGood: status.lastGood,
  stateOutcome: status.stateOutcome,
  changed: status.changed,
  standby: status.standby,
  offer: status.offer,
  bound: status.bound,
  autoFollow: status.autoFollow,
  plugin: status.plugin,
  placeholder: status.placeholder,
  crash: status.crash,
  error: status.error,
  watch: status.watch,
  watching: status.watching,
  build: status.build,
  pinned: status.pinned,
  isolation: status.isolation,
  isolationChoice: status.isolationChoice,
  adapted: status.adapted,
  loading: status.loading,
  preset: status.preset,
});

/** One slot of the mock's chain. The selected slot's fields live in the status, and are
 * kept here while another slot is selected. */
type MockSlot = { id: SlotId; role: SlotRole; bypass: boolean; solo: boolean; mix: number; fields: SlotFields };

/** The in-memory rack, with what a test or a preview does to it from outside: a plugin
 * asking for its context menu, and a MIDI controller moving. */
export type MockRackClient = RackClient & {
  /** Shows a context menu, as a hosted plugin asks for one (the demo menu when left out). */
  openMenu(menu?: PopupMenuStatus): void;
  /** A MIDI controller moves: while a macro is learnt, it is bound to it (channels from 0). */
  moveController(channel: number, controller: number): void;
  /** Slot `slot` starts loading `name` in the background, until its load is cancelled
   * (plugins otherwise load at once here). */
  startLoading(slot: SlotId, name: string): void;
};

/** An in-memory rack, with a chain of slots (one, empty, at first). */
export function createMockRackClient(
  options: {
    kind?: "effect" | "instrument" | "note-effect";
    catalog?: CatalogEntry[];
    badge?: string;
    /** The rack's main input and output layouts (an effect's; an instrument takes the
     * output's): stereo when left out. */
    main?: BusShape;
    /** The hosted plugins keep presets saved through them (`PresetList.canSaveToPlugin`). */
    pluginPresets?: boolean;
  } = {},
): MockRackClient {
  let catalog = (options.catalog ?? demoCatalog).map((entry) => ({ ...entry }));
  const params: MappableParam[] = ["Gain", "Mix", "Tone", "Drive"].map((name, id) => ({ id, name, module: "" }));
  // The user's presets, by plugin identifier, and those saved in the plugins themselves.
  const userPresets = new Map<string, string[]>();
  const savedInPlugin = new Map<string, PluginPreset[]>();
  let nextPluginPreset = -1;
  const pluginPresets = () => [...demoPresets, ...(savedInPlugin.get(pluginKey()) ?? [])];
  const pluginKey = () => status.plugin?.identifier ?? "";
  let status: RackStatus = {
    ...emptySlot(),
    editorWindow: "attached",
    editorWindowChoice: true,
    latencyMode: { mode: "exact" },
    bypass: false,
    latency: 0,
    pendingLatency: 0,
    badge: options.badge ?? null,
    notes: false,
    scan: idle,
    editor: { width: 820, height: 560, drawer: false, error: null },
  };
  const macros: MacroInfo[] = Array.from({ length: 128 }, (_, index) => ({
    index,
    name: `Macro ${index + 1}`,
    value: 0.5,
    paramId: null,
    paramName: null,
    present: false,
    flag: null,
  }));
  const kind = options.kind ?? "effect";
  const [rackInputs, rackOutputs] = mockBuses(kind, options.main ?? stereo);
  const width = (buses: BusShape[]) => buses.reduce((sum, bus) => sum + bus.channels, 0);
  const identity = (inputs: number, outputs: number) => ({
    inputs,
    outputs,
    gains: Array.from({ length: inputs * outputs }, (_, cell) => (cell % inputs === Math.floor(cell / inputs) ? 1 : 0)),
  });
  // A stereo plugin: the rack's channels into its two and back, channel n to n.
  let matrix: MatrixInfo = {
    input: rackInputs.length ? identity(width(rackInputs), 2) : null,
    output: rackOutputs.length ? identity(2, width(rackOutputs)) : null,
    inputCustom: false,
    outputCustom: false,
    rackInputs,
    rackOutputs,
    pluginInputs: [stereo],
    pluginOutputs: [stereo],
  };
  /** Updates macro `index`; does nothing past the last macro. */
  const withMacro = (index: number, fields: Partial<MacroInfo>) => {
    const macro = macros[index];
    if (macro) macros[index] = { ...macro, ...fields };
  };
  const remap = () => {
    macros.forEach((_, index) => {
      const param = status.plugin ? params[index] : undefined;
      withMacro(index, param ? mappedTo(index, param) : unmapped(index));
    });
  };
  const ok = () => Promise.resolve();
  const refuse = (message: string) => Promise.reject(new Error(message));

  // The chain. An instrument rack's instruments are sources, which start it.
  const roleOf = (entryKind: CatalogEntry["kind"] | null): SlotRole =>
    kind === "instrument" && (entryKind === null || entryKind === "instrument") ? "source" : "processor";
  const slots = new Map<SlotId, MockSlot>([
    [1, { id: 1, role: roleOf(null), bypass: false, solo: false, mix: 1, fields: emptySlot() }],
  ]);
  let topology: Step[] = [{ slot: 1 }];
  let selected: SlotId = 1;
  let nextSlot = 2;
  let chainError: string | null = null;
  let menu: PopupMenuStatus | null = null;
  let learning: number | null = null;
  // The rack's items for a parameter, from its menu or its row.
  const paramAction = (paramId: number, action: number) => {
    const param = status.plugin ? params.find((each) => each.id === paramId) : undefined;
    if (!param) return refuse(`the plugin has no parameter ${paramId}`);
    const mapped = macros.find((macro) => macro.paramId === param.id);
    if (action === LEARN_ACTION) learning = mapped?.index ?? 0;
    else if (action === UNMAP_ACTION) {
      if (mapped) withMacro(mapped.index, unmapped(mapped.index));
    } else if (macros[action - MAP_ACTION]) withMacro(action - MAP_ACTION, mappedTo(action - MAP_ACTION, param));
    else return refuse(`the rack has no action ${action}`);
    return ok();
  };
  let midi: MidiBinding[] = [];

  /** Keeps the selected slot's fields with it, from the status. */
  const stash = () => {
    const current = slots.get(selected);
    if (current) current.fields = slotFieldsOf(status);
  };
  const select = (id: SlotId) => {
    const slot = slots.get(id);
    if (!slot) return;
    stash();
    selected = id;
    status = { ...status, ...slot.fields };
  };
  /** Whether a chain keeps every source at its start: the first step, or the start of
   * one of its lanes. */
  const sourcesLead = (steps: Step[]) => {
    const first = steps[0];
    const heads = !first ? [] : "slot" in first ? [first.slot] : first.split.map((lane) => lane[0]);
    return [...slots.values()].every((slot) => slot.role !== "source" || heads.includes(slot.id));
  };
  const placeIn = (steps: Step[] | null): Promise<void> => {
    if (!steps) return refuse("there is no such place in the chain");
    if (!sourcesLead(steps)) return refuse("an instrument starts the chain: put it first, or beside another");
    topology = steps;
    return ok();
  };
  const withSlotDo = (id: SlotId, change: (slot: MockSlot) => void) => {
    const slot = slots.get(id);
    if (!slot) return refuse(`no slot ${id}`);
    change(slot);
    return ok();
  };
  /** Each slot as the status lists it: bypassed by its own bypass, the rack's or another
   * slot's solo; muted in a lane beside a soloed one, or past the first while the rack is
   * bypassed. */
  const slotStatus = (): SlotStatus[] => {
    const soloed = [...slots.values()].some((slot) => slot.solo);
    const muted = new Set<SlotId>();
    for (const step of topology) {
      if ("slot" in step) continue;
      const soloLane = step.split.findIndex((lane) => lane.some((id) => slots.get(id)?.solo));
      step.split.forEach((lane, index) => {
        const out = status.bypass ? index > 0 : soloLane >= 0 && index !== soloLane;
        if (out) lane.forEach((id) => muted.add(id));
      });
    }
    return chainSlots(topology).flatMap((id) => {
      const slot = slots.get(id);
      if (!slot) return [];
      const fields = id === selected ? slotFieldsOf(status) : slot.fields;
      return [
        {
          ...fields,
          id,
          role: slot.role,
          placed: true,
          bypass: slot.bypass,
          solo: slot.solo,
          mix: slot.mix,
          bypassed: slot.bypass || status.bypass || (soloed && !slot.solo && slot.role !== "source"),
          muted: muted.has(id),
        },
      ];
    });
  };

  const client: MockRackClient = {
    hello: () =>
      Promise.resolve({
        name: {
          effect: "Nova Dev Rack FX",
          instrument: "Nova Dev Rack Instrument",
          "note-effect": "Nova Dev Rack MIDI FX",
        }[kind],
        kind,
        audio: kind !== "note-effect",
        macros: 128,
        badge: options.badge ?? null,
        inputs: matrix.rackInputs,
        outputs: matrix.rackOutputs,
      }),
    status: () =>
      Promise.resolve(
        structuredClone({
          ...status,
          topology,
          selected,
          slots: slotStatus(),
          chainError,
          menu,
          learning,
          midi,
        }),
      ),
    catalog: (query) => {
      const entries = catalog
        .filter((entry) => matches(entry, query))
        .sort((first, second) =>
          query.recentOnly
            ? (first.recent ?? 0) - (second.recent ?? 0)
            : Number(second.favourite) - Number(first.favourite) || first.name.localeCompare(second.name),
        );
      const vendors = [...new Set(catalog.map((entry) => entry.vendor))].sort();
      return Promise.resolve({
        entries,
        vendors,
        failures: [
          {
            path: "/Library/Audio/Plug-Ins/CLAP/Crashy.clap",
            summary: "Crashed while being scanned",
            error: "the plugin crashed the scanner (signal 11)",
            blocked: true,
          },
        ],
        progress: status.scan,
        sources: ["Installed"],
      });
    },
    rescan: () => {
      status = { ...status, scan: { ...idle, done: catalog.length, total: catalog.length } };
      return ok();
    },
    // The mock's scans end as they start: there is never one to stop or skip in.
    stopScan: ok,
    skipScan: ok,
    setFavourite: (identifier, favourite) => {
      catalog = catalog.map((entry) => (entry.identifier === identifier ? { ...entry, favourite } : entry));
      return ok();
    },
    load: (identifier) => {
      const found = catalog.find((entry) => entry.identifier === identifier);
      if (!found) return Promise.reject(new Error(`${identifier} isn't available`));
      // This one becomes the most recent (0); the others loaded before follow in order.
      const earlier = catalog
        .filter((entry) => entry.recent !== null && entry.identifier !== identifier)
        .sort((first, second) => (first.recent ?? 0) - (second.recent ?? 0))
        .map((entry) => entry.identifier);
      catalog = catalog.map((entry) => {
        const place = earlier.indexOf(entry.identifier);
        return { ...entry, recent: entry.identifier === identifier ? 0 : place >= 0 ? place + 1 : null };
      });
      status = {
        ...status,
        state: "live",
        preset: null,
        standby: null,
        offer: null,
        bound: { source: found.source, identity: identifier },
        error: null,
        crash: null,
        placeholder: null,
        plugin: {
          identifier,
          name: found.name,
          vendor: found.vendor,
          format: found.format,
          path: found.path,
          version: found.version,
          source: found.source,
          isolation: status.isolation,
          hasEditor: found.hasEditor ?? false,
          editor: status.isolation === "in-process" ? "embedded" : "floating",
        },
      };
      remap();
      return ok();
    },
    presets: () => {
      if (!status.plugin) return Promise.reject(new Error("no plugin is hosted"));
      return Promise.resolve({
        plugin: structuredClone(pluginPresets()),
        user: [...(userPresets.get(pluginKey()) ?? [])],
        current: status.preset,
        canSave: true,
        canSaveToPlugin: options.pluginPresets ?? false,
      });
    },
    loadPreset: (preset) => {
      const found = pluginPresets().find((each) => JSON.stringify(each.preset) === JSON.stringify(preset));
      if (!found) return Promise.reject(new Error("that preset isn't one of this plugin's"));
      status = { ...status, preset: found.name };
      return ok();
    },
    loadUserPreset: (name) => {
      if (!userPresets.get(pluginKey())?.includes(name)) return Promise.reject(new Error(`${name}: not found`));
      status = { ...status, preset: name };
      return ok();
    },
    saveUserPreset: (name) => {
      if (!status.plugin) return Promise.reject(new Error("no plugin is hosted"));
      if (!name.trim() || /[/\\:]/.test(name)) return Promise.reject(new Error("a preset needs a plain name"));
      const names = userPresets.get(pluginKey()) ?? [];
      if (!names.includes(name)) names.push(name);
      userPresets.set(
        pluginKey(),
        names.sort((a, b) => a.localeCompare(b)),
      );
      status = { ...status, preset: name };
      return ok();
    },
    savePluginPreset: (name) => {
      if (!status.plugin) return Promise.reject(new Error("no plugin is hosted"));
      if (!options.pluginPresets) return Promise.reject(new Error(`${status.plugin.name} keeps no presets of its own`));
      const chosen = name.trim();
      if (!chosen) return Promise.reject(new Error("a preset needs a name"));
      const kept = (savedInPlugin.get(pluginKey()) ?? []).filter((each) => each.name !== chosen);
      const number = nextPluginPreset--;
      kept.push({ name: chosen, category: "", creator: "", factory: false, preset: { kind: "au-user", number } });
      savedInPlugin.set(pluginKey(), kept);
      status = { ...status, preset: chosen };
      return ok();
    },
    deletePluginPreset: (preset) => {
      const kept = savedInPlugin.get(pluginKey()) ?? [];
      const found = kept.find((each) => JSON.stringify(each.preset) === JSON.stringify(preset));
      if (!found) return Promise.reject(new Error("that preset isn't one the user saved in this plugin"));
      savedInPlugin.set(
        pluginKey(),
        kept.filter((each) => each !== found),
      );
      if (status.preset === found.name) status = { ...status, preset: null };
      return ok();
    },
    deleteUserPreset: (name) => {
      userPresets.set(
        pluginKey(),
        (userPresets.get(pluginKey()) ?? []).filter((each) => each !== name),
      );
      if (status.preset === name) status = { ...status, preset: null };
      return ok();
    },
    cancelLoad: (slot) => {
      if (slot === undefined || slot === selected) {
        status = { ...status, loading: null };
        return ok();
      }
      return withSlotDo(slot, (each) => (each.fields = { ...each.fields, loading: null }));
    },
    reload: () => {
      const build = (status.build ?? 1) + (status.watch ? 1 : 0);
      const rebuilt = status.watch && status.plugin;
      status = {
        ...status,
        crash: null,
        build,
        lastGood: rebuilt ? { version: `build ${build - 1}` } : status.lastGood,
        changed: rebuilt ? `build ${build}` : status.changed,
        stateOutcome: { kind: "restored" },
      };
      return ok();
    },
    rollback: () => {
      if (!status.lastGood) return Promise.reject(new Error("no earlier build to go back to"));
      status = { ...status, crash: null, build: Math.max(1, (status.build ?? 2) - 1), lastGood: null, changed: null };
      return ok();
    },
    changes: () =>
      Promise.resolve(
        status.changed
          ? {
              from: status.lastGood?.version ?? "",
              to: status.changed,
              added: ["Drive"],
              removed: ["Mix"],
              renamed: [{ from: "Mode", to: "Character" }],
              renumbered: [],
              ranges: [{ name: "Cutoff", from: [20, 20000], to: [20, 10000] }],
              undecided: [],
              buses: { from: [[2], [2]], to: [[2, 2], [2]] },
              notes: null,
              latency: { from: 0, to: 64 },
              tail: null,
              editor: null,
              state: status.stateOutcome,
            }
          : null,
      ),
    loadPlaceholderPath: () =>
      Promise.reject(
        new Error("outside the plugin folders: install the plugin, or watch its build from the rack's settings"),
      ),
    unload: () => {
      status = { ...status, plugin: null, state: "empty", standby: null, offer: null, bound: null };
      remap();
      return ok();
    },
    setWatch: (on) => {
      status = { ...status, watch: on, watching: on ? (status.plugin?.path ?? null) : null, build: on ? 1 : null };
      return ok();
    },
    watchBundle: (path) => {
      status = { ...status, watch: true, watching: path, build: 1 };
      return ok();
    },
    devBuilds: () =>
      Promise.resolve(["/Users/me/my-synth/target/nova-plugins/my-synth/nova/plugins/debug/My Synth.clap"]),
    setPinned: (on) => {
      status = { ...status, pinned: on };
      return ok();
    },
    setAutoFollow: (on) => {
      status = { ...status, autoFollow: on };
      return ok();
    },
    follow: () => {
      const offer = status.offer;
      status = { ...status, standby: offer ? null : status.standby, offer: null, state: offer ? "live" : status.state };
      return offer ? client.load(offer.identifier) : ok();
    },
    stay: () => {
      status = { ...status, standby: null, offer: null, state: status.plugin ? "live" : status.state };
      return ok();
    },
    setBypass: (on) => {
      status = { ...status, bypass: on };
      return ok();
    },
    setIsolation: (mode) => {
      status = {
        ...status,
        isolation: mode,
        plugin: status.plugin
          ? { ...status.plugin, isolation: mode, editor: mode === "in-process" ? "embedded" : "floating" }
          : null,
      };
      return ok();
    },
    setEditorWindow: (mode) => {
      status = { ...status, editorWindow: mode };
      return ok();
    },
    setLatency: (mode) => {
      status = { ...status, latencyMode: mode };
      return ok();
    },
    macros: () =>
      Promise.resolve({
        macros: structuredClone(macros),
        params: status.plugin ? params : [],
        paramMenu: paramMenu(macros.length),
      }),
    mapMacro: (index, paramId) => {
      const param = params.find((candidate) => candidate.id === paramId);
      withMacro(index, param ? mappedTo(index, param) : unmapped(index));
      return ok();
    },
    acceptMacro: (index) => {
      const flag = macros[index]?.flag;
      const suggested = flag?.kind === "ambiguous" ? flag.candidates[0]?.paramId : undefined;
      const chosen = params.find((param) => param.id === suggested);
      withMacro(index, chosen ? mappedTo(index, chosen) : { flag: null });
      return ok();
    },
    autoMapMacros: () => {
      remap();
      return ok();
    },
    matrix: () => Promise.resolve(structuredClone(matrix)),
    setMatrix: (input, custom) => {
      const standard = input ? identity(width(rackInputs), 2) : identity(2, width(rackOutputs));
      matrix = input
        ? { ...matrix, input: custom ?? standard, inputCustom: custom !== null }
        : { ...matrix, output: custom ?? standard, outputCustom: custom !== null };
      return ok();
    },
    diagnostics: () =>
      Promise.resolve({
        name: status.plugin?.name ?? "",
        format: status.plugin?.format ?? "",
        version: status.plugin?.version ?? "",
        isolation: status.isolation,
        processId: status.plugin ? 4242 : null,
        latency: 0,
        reportedLatency: 0,
        tail: null,
        inputs: [2],
        outputs: [2],
        midiInput: false,
        params: params.length,
        load: { average: 0.04, peak: 0.09, blocks: 375 },
        threadViolations: 0,
        dropouts: [0, 0],
        timings: { loadMs: 41, stateMs: 2, activateMs: 6, totalMs: 49 },
        log: status.plugin ? [{ atMs: 12, level: "info", message: `loaded ${status.plugin.name}` }] : [],
      }),
    focusEditor: ok,
    openEditor: ok,
    setDrawer: (open) => {
      status = { ...status, editor: status.editor ? { ...status.editor, drawer: open } : null };
      return ok();
    },
    reportBypassBox: ok,
    kill: () => {
      status = { ...status, crash: "the plugin's process died (signal 9)" };
      return ok();
    },
    // A plugin loads at once here, so a slot joins the chain as it is added.
    addSlot: async (at, identifier) => {
      const found = catalog.find((entry) => entry.identifier === identifier);
      if (!found) throw new Error(`${identifier} isn't available`);
      const id = nextSlot;
      const role = roleOf(found.kind);
      slots.set(id, { id, role, bypass: false, solo: false, mix: 1, fields: emptySlot() });
      // As the rack does: an instrument added after the instruments is layered beside them.
      const first = heads(topology)[0];
      const placed = withSlot(topology, id, at);
      const layered =
        role === "source" && first !== undefined && placed && !heads(placed).includes(id)
          ? withSlot(topology, id, { parallelTo: first })
          : placed;
      try {
        await placeIn(layered);
      } catch (error) {
        slots.delete(id);
        throw error;
      }
      nextSlot += 1;
      chainError = null;
      select(id);
      await client.load(identifier);
      return id;
    },
    removeSlot: (id) => {
      if (!slots.has(id)) return refuse(`no slot ${id}`);
      if (slots.size === 1) return client.unload();
      // The slot before it is selected, else the one after.
      const order = chainSlots(topology);
      const at = order.indexOf(id);
      const beside = order[at - 1] ?? order[at + 1];
      topology = withoutSlot(topology, id);
      slots.delete(id);
      if (id === selected && beside !== undefined) select(beside);
      return ok();
    },
    moveSlot: (id, to) => {
      if (!locate(topology, id)) return refuse(`no slot ${id}`);
      return placeIn(withSlot(withoutSlot(topology, id), id, to));
    },
    selectSlot: (id) => {
      if (!slots.has(id)) return refuse(`no slot ${id}`);
      select(id);
      return ok();
    },
    setSlotBypass: (id, on) => withSlotDo(id, (slot) => (slot.bypass = on)),
    setSlotSolo: (id, on) => withSlotDo(id, (slot) => (slot.solo = on)),
    setSlotMix: (id, mix) => withSlotDo(id, (slot) => (slot.mix = Math.min(1, Math.max(0, mix)))),
    // The rack's items act on the menu's parameter; the plugin's do nothing here.
    chooseMenuItem: (choice) => {
      if (!menu) return refuse("no menu is open");
      const { target } = menu;
      menu = null;
      if (choice === "Dismissed" || !("Host" in choice) || target === "Global") return ok();
      return paramAction(target.Param, choice.Host);
    },
    paramAction: (paramId, action) => paramAction(paramId, action),
    learnMidi: (index) => {
      if (!macros[index]) return refuse(`no macro ${index + 1}`);
      learning = index;
      return ok();
    },
    cancelLearn: () => {
      learning = null;
      return ok();
    },
    forgetMidi: (index) => {
      midi = midi.filter((binding) => binding.index !== index);
      return ok();
    },
    openMenu: (shown) => {
      menu = shown ?? demoMenu(selected);
    },
    startLoading: (slot, name) => {
      const loading = { name, seconds: 0, background: true };
      if (slot === selected) status = { ...status, loading };
      else void withSlotDo(slot, (each) => (each.fields = { ...each.fields, loading }));
    },
    moveController: (channel, controller) => {
      if (learning === null) return;
      const index = learning;
      midi = [
        ...midi.filter((binding) => binding.channel !== channel || binding.controller !== controller),
        { channel, controller, index },
      ];
      learning = null;
    },
  };
  return client;
}
