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
import type {
  BusShape,
  CatalogEntry,
  CatalogQuery,
  MacroInfo,
  MappableParam,
  MatrixInfo,
  PluginPreset,
  RackStatus,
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

/** An in-memory rack. */
export function createMockRackClient(
  options: {
    kind?: "effect" | "instrument" | "note-effect";
    catalog?: CatalogEntry[];
    badge?: string;
    /** The rack's main input and output layouts (an effect's; an instrument takes the
     * output's): stereo when left out. */
    main?: BusShape;
  } = {},
): RackClient {
  let catalog = (options.catalog ?? demoCatalog).map((entry) => ({ ...entry }));
  const params: MappableParam[] = ["Gain", "Mix", "Tone", "Drive"].map((name, id) => ({ id, name, module: "" }));
  // The user's presets, by plugin identifier.
  const userPresets = new Map<string, string[]>();
  const pluginKey = () => status.plugin?.identifier ?? "";
  let status: RackStatus = {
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
    editorWindow: "attached",
    editorWindowChoice: true,
    latencyMode: { mode: "exact" },
    bypass: false,
    latency: 0,
    pendingLatency: 0,
    badge: options.badge ?? null,
    adapted: false,
    notes: false,
    scan: idle,
    loading: null,
    preset: null,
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
  const oneSlot = () => Promise.reject(new Error("the mock rack has one slot"));
  const client: RackClient = {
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
    status: () => Promise.resolve(structuredClone(status)),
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
        plugin: structuredClone(demoPresets),
        user: [...(userPresets.get(pluginKey()) ?? [])],
        current: status.preset,
        canSave: true,
      });
    },
    loadPreset: (preset) => {
      const found = demoPresets.find((each) => JSON.stringify(each.preset) === JSON.stringify(preset));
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
    deleteUserPreset: (name) => {
      userPresets.set(
        pluginKey(),
        (userPresets.get(pluginKey()) ?? []).filter((each) => each !== name),
      );
      if (status.preset === name) status = { ...status, preset: null };
      return ok();
    },
    cancelLoad: () => {
      status = { ...status, loading: null };
      return ok();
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
    macros: () => Promise.resolve({ macros: structuredClone(macros), params: status.plugin ? params : [] }),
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
    // The mock rack has one slot, 1.
    addSlot: () => oneSlot(),
    removeSlot: (slot) => (slot === 1 ? client.unload() : oneSlot()),
    moveSlot: () => oneSlot(),
    selectSlot: (slot) => (slot === 1 ? ok() : oneSlot()),
    setSlotBypass: (slot) => (slot === 1 ? ok() : oneSlot()),
    setSlotSolo: (slot) => (slot === 1 ? ok() : oneSlot()),
    setSlotMix: (slot) => (slot === 1 ? ok() : oneSlot()),
    chooseMenuItem: () => Promise.reject(new Error("no menu is open")),
    learnMidi: () => ok(),
    cancelLearn: () => ok(),
    forgetMidi: () => ok(),
  };
  return client;
}
