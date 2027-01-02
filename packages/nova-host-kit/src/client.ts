// An in-memory rack with the same interface is in "@freqlab/nova-host-kit/mock".
import type {
  CatalogQuery,
  ChainPosition,
  CatalogResult,
  ChangeSummary,
  ChannelMatrix,
  Diagnostics,
  EditorWindow,
  Isolation,
  LatencyMode,
  MacroList,
  MatrixInfo,
  MenuChoice,
  PresetList,
  PresetRef,
  RackInfo,
  RackStatus,
  SlotId,
} from "./types";

/** Calls one of the plugin's commands with its arguments and resolves to its reply
 * (`invoke` from `@freqlab/nova-frontend-runtime`). */
export type Invoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;

/** The rack's commands as typed calls, each resolving with the plugin's reply or rejecting
 * with its error. */
export type RackClient = {
  /** What the rack is: its name, kind, macros and buses. */
  hello(): Promise<RackInfo>;
  /** The slot, the hosted plugin and the rack's settings. */
  status(): Promise<RackStatus>;
  /** Every source's entries that match `query`, and the installed plugins' scan. */
  catalog(query: CatalogQuery): Promise<CatalogResult>;
  /** Starts a scan of the installed plugins in the background: changed files only, or
   * (`full`) every file again. Files in `retry` are unblocked first; a scan already
   * running is left to finish. */
  rescan(full?: boolean, retry?: string[]): Promise<void>;
  /** Stops the running scan, keeping what it found; the files it didn't finish are
   * scanned next time. */
  stopScan(): Promise<void>;
  /** Skips a file in the running scan: its scanner process is killed, and the file is
   * blocked until it is retried. */
  skipScan(path: string): Promise<void>;
  /** Adds a plugin to the favourites, or removes it. */
  setFavourite(identifier: string, favourite: boolean): Promise<void>;
  /** Loads a plugin and swaps it in; with `source`, only that source may resolve it. */
  load(identifier: string, source?: string): Promise<void>;
  /** Gives up the plugin loading into `slot` (default: the selected one); what it had stays,
   * and a slot still joining the chain goes. */
  cancelLoad(slot?: SlotId): Promise<void>;
  /** The hosted plugin's presets and the user's. */
  presets(): Promise<PresetList>;
  /** Loads one of the hosted plugin's presets, as `presets` listed it. */
  loadPreset(preset: PresetRef): Promise<void>;
  /** Loads the user's preset `name`. */
  loadUserPreset(name: string): Promise<void>;
  /** Saves the hosted plugin's state as the user's preset `name`, replacing one of that name. */
  saveUserPreset(name: string): Promise<void>;
  /** Deletes the user's preset `name`. */
  deleteUserPreset(name: string): Promise<void>;
  /** Saves the hosted plugin's state as its own preset `name`, where it keeps them
   * (`PresetList.canSaveToPlugin`), replacing one of the user's of that name. */
  savePluginPreset(name: string): Promise<void>;
  /** Deletes one of the plugin's own presets the user saved through it, as `presets`
   * listed it (not a factory one). */
  deletePluginPreset(preset: PresetRef): Promise<void>;
  /** Reloads the hosted plugin from its source (a new build, or after a crash), with its
   * state. */
  reload(): Promise<void>;
  /** Loads the last build that worked again, with its state and mapping. */
  rollback(): Promise<void>;
  /** What the last new build changed, or null. */
  changes(): Promise<ChangeSummary | null>;
  /** Unloads the hosted plugin, leaving the slot empty. */
  unload(): Promise<void>;
  /** Loads a missing plugin from its saved path: only inside the standard plugin folders
   * or a bundle approved on this machine (a project alone never loads a file). */
  loadPlaceholderPath(): Promise<void>;
  /** Turns watching on or off: while on, the slot follows new builds of the hosted
   * plugin's bundle. */
  setWatch(on: boolean): Promise<void>;
  /** Loads a bundle (a `nova build` output) and watches it. */
  watchBundle(path: string): Promise<void>;
  /** The `nova build` outputs of a project folder (the one holding `src-plugin`), newest
   * first. */
  devBuilds(project: string): Promise<string[]>;
  /** Pins the plugin: while on, sources may not switch it. */
  setPinned(on: boolean): Promise<void>;
  /** Follow a source to another identity without asking. */
  setAutoFollow(on: boolean): Promise<void>;
  /** Follow the source to what it offers (from standby, or an offer). */
  follow(): Promise<void>;
  /** Stay with the current build: leaves standby, declines the offer. */
  stay(): Promise<void>;
  /** Sets the rack's bypass parameter, as the host would. */
  setBypass(on: boolean): Promise<void>;
  /** Hosts the plugin in `mode`, reloaded with its state. */
  setIsolation(mode: Isolation): Promise<void>;
  /** Where an editor that can't be embedded shows, moving one that is open. */
  setEditorWindow(mode: EditorWindow): Promise<void>;
  /** Sets how the rack reports latency; a fixed budget is at most 192000 samples. */
  setLatency(mode: LatencyMode): Promise<void>;
  /** The macros, the hosted parameters they can drive, and the rack's items for one. */
  macros(): Promise<MacroList>;
  /** Maps the macro at `index` to a hosted parameter; `null` unmaps it. */
  mapMacro(index: number, paramId: number | null): Promise<void>;
  /** Settles a flagged macro as suggested (its first candidate, or keeps the clamped value). */
  acceptMacro(index: number): Promise<void>;
  /** Maps every macro, in order, to the hosted plugin's mappable parameters, replacing any
   * mapping. */
  autoMapMacros(): Promise<void>;
  /** Does one of the rack's items (`macros().paramMenu`) for a hosted parameter, as picking
   * it in the plugin's own context menu would. */
  paramAction(paramId: number, action: number): Promise<void>;
  /** The routing matrices around the hosted plugin and the buses they connect. */
  matrix(): Promise<MatrixInfo>;
  /** Sets the input matrix (`input` true) or the output one; `null` resets it to the
   * default for the buses. */
  setMatrix(input: boolean, matrix: ChannelMatrix | null): Promise<void>;
  /** What the diagnostics panel shows about the hosted plugin. */
  diagnostics(): Promise<Diagnostics>;
  /** Brings a floating editor to the front. */
  focusEditor(): Promise<void>;
  /** Opens the hosted editor again, after the user closed it. */
  openEditor(): Promise<void>;
  /** Tells the plugin whether a drawer covers the hosted editor. */
  setDrawer(open: boolean): Promise<void>;
  /** Where the bypass button is, in CSS pixels from the editor's top-left corner (`null`
   * when it isn't shown), so a host's "parameter under the mouse" (VST3 IParameterFinder)
   * finds the bypass parameter there. */
  reportBypassBox(box: ControlRect | null): Promise<void>;
  /** Ends an out-of-process plugin's helper as a crash would, to try crash handling. */
  kill(): Promise<void>;
  /** Adds a slot loading a plugin as `load` does (with `source`, only that source may
   * resolve it), and resolves to its ID. Once the plugin has loaded the slot joins the
   * chain at `at` and is selected; a load that fails removes it (`RackStatus.chainError`
   * says why). */
  addSlot(at: ChainPosition, identifier: string, source?: string): Promise<SlotId>;
  /** Removes a slot: its macros are unmapped and the slot beside it is selected. The only
   * slot is emptied instead. */
  removeSlot(slot: SlotId): Promise<void>;
  /** Moves a slot to `to`, a place as the chain is without it. */
  moveSlot(slot: SlotId, to: ChainPosition): Promise<void>;
  /** Shows a slot in the editor. */
  selectSlot(slot: SlotId): Promise<void>;
  /** The user's bypass of one slot. */
  setSlotBypass(slot: SlotId, on: boolean): Promise<void>;
  /** The user's solo of one slot: every other slot that isn't an instrument is bypassed,
   * and the lanes beside it are left out. */
  setSlotSolo(slot: SlotId, on: boolean): Promise<void>;
  /** The plugin's share of a slot's output, 0 to 1. */
  setSlotMix(slot: SlotId, mix: number): Promise<void>;
  /** What the user did with the context menu a plugin asked for (`status.menu`). */
  chooseMenuItem(choice: MenuChoice): Promise<void>;
  /** The next MIDI controller that moves drives macro `index`. */
  learnMidi(index: number): Promise<void>;
  /** Stops learning. */
  cancelLearn(): Promise<void>;
  /** The controllers bound to macro `index` no longer drive it. */
  forgetMidi(index: number): Promise<void>;
};

/** The rectangle a control covers: `[x, y, width, height]` in CSS pixels. */
export type ControlRect = readonly [x: number, y: number, width: number, height: number];

/** A client over the plugin's commands (`invoke` from `@freqlab/nova-frontend-runtime`). */
export function createRackClient(invoke: Invoke): RackClient {
  const call = <T>(command: string, args?: Record<string, unknown>) => invoke(command, args) as Promise<T>;
  const done = (command: string, args?: Record<string, unknown>) => call<unknown>(command, args).then(() => undefined);
  return {
    hello: () => call("rack.hello"),
    status: () => call("rack.status"),
    catalog: (query) => call("rack.catalog.query", { query }),
    rescan: (full = false, retry = []) => done("rack.catalog.rescan", { full, retry }),
    stopScan: () => done("rack.catalog.stop"),
    skipScan: (path) => done("rack.catalog.skip", { path }),
    setFavourite: (identifier, favourite) => done("rack.catalog.favourite", { identifier, favourite }),
    load: (identifier, source) => done("rack.load", { identifier, source: source ?? null }),
    cancelLoad: (slot) => done("rack.load.cancel", slot === undefined ? {} : { slot }),
    presets: () => call<PresetList>("rack.presets"),
    loadPreset: (preset) => done("rack.presets.load", { preset }),
    loadUserPreset: (name) => done("rack.presets.loadUser", { name }),
    saveUserPreset: (name) => done("rack.presets.save", { name }),
    deleteUserPreset: (name) => done("rack.presets.delete", { name }),
    savePluginPreset: (name) => done("rack.presets.saveToPlugin", { name }),
    deletePluginPreset: (preset) => done("rack.presets.deleteFromPlugin", { preset }),
    reload: () => done("rack.reload"),
    rollback: () => done("rack.rollback"),
    changes: () => call("rack.changes"),
    unload: () => done("rack.unload"),
    loadPlaceholderPath: () => done("rack.placeholder.loadPath"),
    setWatch: (on) => done("rack.watch", { on }),
    watchBundle: (path) => done("rack.watch.bundle", { path }),
    devBuilds: (project) => call<{ bundles: string[] }>("rack.devBuilds", { project }).then((reply) => reply.bundles),
    setPinned: (on) => done("rack.pin", { on }),
    setAutoFollow: (on) => done("rack.autoFollow", { on }),
    follow: () => done("rack.follow"),
    stay: () => done("rack.stay"),
    setBypass: (on) => done("rack.bypass", { on }),
    setIsolation: (mode) => done("rack.isolation", { mode }),
    setEditorWindow: (mode) => done("rack.editorWindow", { mode }),
    setLatency: (mode) => done("rack.latency", { mode }),
    macros: () => call("rack.macros"),
    mapMacro: (index, paramId) => done("rack.macros.map", { index, paramId }),
    acceptMacro: (index) => done("rack.macros.accept", { index }),
    autoMapMacros: () => done("rack.macros.auto"),
    paramAction: (paramId, action) => done("rack.params.action", { paramId, action }),
    matrix: () => call("rack.matrix"),
    setMatrix: (input, matrix) => done("rack.matrix.set", { input, matrix }),
    diagnostics: () => call("rack.diagnostics"),
    focusEditor: () => done("rack.editor.focus"),
    openEditor: () => done("rack.editor.open"),
    setDrawer: (open) => done("rack.ui.drawer", { open }),
    reportBypassBox: (box) => done("rack.controls", { bypass: box }),
    kill: () => done("rack.kill"),
    addSlot: (at, identifier, source) =>
      call<{ slot: SlotId }>("rack.chain.add", { at, identifier, source: source ?? null }).then((reply) => reply.slot),
    removeSlot: (slot) => done("rack.chain.remove", { slot }),
    moveSlot: (slot, to) => done("rack.chain.move", { slot, to }),
    selectSlot: (slot) => done("rack.slot.select", { slot }),
    setSlotBypass: (slot, on) => done("rack.slot.bypass", { slot, on }),
    setSlotSolo: (slot, on) => done("rack.slot.solo", { slot, on }),
    setSlotMix: (slot, mix) => done("rack.slot.mix", { slot, mix }),
    chooseMenuItem: (choice) => done("rack.menu.choose", { choice }),
    learnMidi: (index) => done("rack.learn", { index }),
    cancelLearn: () => done("rack.learn.cancel", {}),
    forgetMidi: (index) => done("rack.learn.forget", { index }),
  };
}
