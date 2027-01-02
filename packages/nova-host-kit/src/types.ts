// The shapes nova_host_kit's rack commands send (crates/nova_host_kit/src/rack/commands.rs).

/** What a plugin does, for the browser's kind filter: a note effect processes notes, an
 * analyzer reads audio without changing it. */
export type Kind = "instrument" | "effect" | "note-effect" | "analyzer" | "other";
/** The main output bus's shape, for the layout filter: `none` has no audio output,
 * `surround` more than two channels, `unknown` wasn't created by the scan. */
export type LayoutClass = "none" | "mono" | "stereo" | "surround" | "unknown";
/** Where a hosted plugin runs: in the host's process, or in a helper process that contains
 * its crashes and hangs. */
export type Isolation = "in-process" | "out-of-process";

/** Where an editor that can't be embedded shows (a plugin out of process, on macOS):
 * over the rack, moving with its window, or in a window of its own, beside the rack's and
 * left where the user puts it. */
export type EditorWindow = "attached" | "separate";

/** One plugin a source offers. */
export type CatalogEntry = {
  /** Unique across formats (`clap:com.vendor.plugin`, `au:aufx:dely:appl`). */
  identifier: string;
  /** The plugin's ID in its format (a CLAP ID, a VST3 class ID, an AU's
   * `type:subtype:manufacturer`). */
  id: string;
  name: string;
  /** May be empty. */
  vendor: string;
  version: string;
  /** `CLAP`, `VST3`, `AU` or `AUv3`. */
  format: string;
  /** What the plugin does, from its features (an AU's from its type). */
  kind: Kind;
  /** The plugin's file or bundle. */
  path: string;
  /** Channels per audio input port, main first (empty when unknown or none). */
  inputs: number[];
  /** Channels per audio output port, main first (empty when unknown or none). */
  outputs: number[];
  layout: LayoutClass;
  /** Takes notes: it has a note input port, or (ports unknown) it is an instrument. */
  midiInput: boolean;
  /** Whether it has an editor; `null` when the scan didn't create the plugin. */
  hasEditor: boolean | null;
  favourite: boolean;
  /** Position in the recent list (0: the last one picked); `null` when not in it. */
  recent: number | null;
  /** The source's name (the "loaded from" badge). */
  source: string;
  /** An icon for the browser: a `data:` URL or a path inside the product's UI bundle. */
  icon: string | null;
};

/** What the browser asks the catalog for; a filter left out or empty matches everything. */
export type CatalogQuery = {
  /** Words that must all appear in the name, vendor, ID or format (any case). */
  text?: string;
  /** `CLAP`, `VST3`, `AU`, `AUv3`; empty for all. */
  formats?: string[];
  /** Kinds to show; empty for all. */
  kinds?: Kind[];
  /** Only this vendor (any case); `null` or empty for all. */
  vendor?: string | null;
  /** Main output shapes to show; empty for all. */
  layouts?: LayoutClass[];
  favouritesOnly?: boolean;
  /** Only recent picks, most recent first. */
  recentOnly?: boolean;
};

/** The current or last scan's progress. */
export type ScanProgress = {
  running: boolean;
  /** Files scanned so far. */
  done: number;
  /** Files to scan. */
  total: number;
  /** The file scanned last. */
  current: string | null;
  /** The files being scanned now, longest first. */
  scanning: ScanningFile[];
  /** The scan was stopped: it is ending, or it ended before scanning every file. */
  stopped: boolean;
  /** Another instance sharing the plugin list is scanning: this one waits for it, shows
   * what it found, and then scans whatever is still new. */
  waiting: boolean;
  /** Why the last scan couldn't run at all (no helper, unwritable cache). */
  error: string | null;
};

/** What loads a preset, in its format's terms (from `RackClient.presets`, passed back as
 * given). */
export type PresetRef =
  | { kind: "clap"; location: "Plugin" | { File: string }; loadKey: string }
  | { kind: "program"; index: number }
  | { kind: "factory"; number: number }
  | { kind: "file"; path: string }
  | { kind: "lv2"; uri: string }
  | { kind: "au-user"; number: number };

/** One of the hosted plugin's presets. */
export type PluginPreset = {
  name: string;
  /** A group to show it under (a feature word, a preset subfolder); empty when none. */
  category: string;
  /** Who made it; empty when not known. */
  creator: string;
  /** It came with the plugin, rather than from the user. */
  factory: boolean;
  preset: PresetRef;
};

/** The hosted plugin's presets and the user's. */
export type PresetList = {
  /** The plugin's own presets, then its preset files. */
  plugin: PluginPreset[];
  /** The names of the user's presets for this plugin. */
  user: string[];
  /** The preset loaded last, until the plugin changes. */
  current: string | null;
  /** User presets can be kept (the rack has a data folder). */
  canSave: boolean;
  /** The plugin keeps presets saved through it, among its own (an Audio Unit v3's user
   * presets, an LV2's preset bundles). */
  canSaveToPlugin: boolean;
};

/** A plugin loading into the rack. */
export type LoadingPlugin = {
  name: string;
  /** Whole seconds it has taken so far. */
  seconds: number;
  /** It loads in its own process, so the DAW goes on meanwhile; in process the DAW waits
   * while it loads, as plugin formats require. */
  background: boolean;
};

/** A file being scanned, while a scan runs. */
export type ScanningFile = {
  /** The plugin file or bundle. */
  path: string;
  /** How long it has taken so far, in seconds. */
  seconds: number;
};

/** A file whose scan failed. */
export type CatalogFailure = {
  path: string;
  /** A few words on why the scan failed, for the user. */
  summary: string;
  /** Why the scan failed, in full. */
  error: string;
  /** Left out of automatic rescans until the user retries it. */
  blocked: boolean;
};

/** The catalog for a query: every source's matching entries, and the installed plugins' scan. */
export type CatalogResult = {
  /** Every source's entries that match; where two sources list the same file, the first's. */
  entries: CatalogEntry[];
  /** Every vendor in the catalog, for the vendor filter. */
  vendors: string[];
  /** Installed plugins whose scan failed. */
  failures: CatalogFailure[];
  /** The installed plugins' current or last scan. */
  progress: ScanProgress;
  /** Every source's name, the installed plugins' first. */
  sources: string[];
};

/** The plugin the slot hosts. */
export type HostedPlugin = {
  /** Unique across formats (`clap:com.vendor.plugin`), as in the catalog. */
  identifier: string;
  name: string;
  /** May be empty. */
  vendor: string;
  /** Its format's name (`CLAP`, `VST3`, `AU`). */
  format: string;
  /** Its file or bundle. */
  path: string;
  /** Its version, as its source named it. */
  version: string | null;
  /** The name of the source it came from. */
  source: string | null;
  isolation: Isolation;
  hasEditor: boolean;
  /** Its editor: closed, embedded in the rack's window, floating in a window of its own
   * (out of process on macOS and Windows), or in a window the plugin made itself (some LV2
   * plugins), which the rack neither holds nor moves. */
  editor: "closed" | "embedded" | "floating" | "own";
};

/** `exact` and `exact-when-stopped` report the hosted plugin's latency and ask the DAW to
 * restart when it changes (at once, or once the transport stops). `fixed` reports a
 * constant, padded budget, so swaps never need a restart. */
export type LatencyMode = { mode: "exact" } | { mode: "exact-when-stopped" } | { mode: "fixed"; samples: number };

/** What the slot is doing. */
export type SlotState = "empty" | "live" | "reloading" | "standby" | "placeholder";

/** Why the slot is in standby (an effect passes its input dry, an instrument is silent). */
export type StandbyReason =
  { kind: "unavailable"; reason: string } | { kind: "disconnected"; reason: string } | { kind: "moved-on" };

/** Another identity a source offers, for Follow. */
export type SourceOffer = {
  source: string;
  identity: string;
  /** The plugin to load for it. */
  identifier: string;
  /** Its build's version. */
  version: string;
};

/** What a new build started from. */
export type StateOutcome =
  { kind: "fresh" } | { kind: "restored" } | { kind: "rebuilt"; values: number } | { kind: "refused" };

/** A value before and after a new build. */
export type Change<T> = {
  from: T;
  to: T;
};
/** Note ports and the dialects they take. */
export type NotePorts = {
  inputs: number;
  outputs: number;
  /** Dialects the inputs take: `clap`, `midi`, `mpe`, `midi2`. */
  dialectsIn: string[];
  /** Dialects the outputs send: `clap`, `midi`, `mpe`, `midi2`. */
  dialectsOut: string[];
};

/** What the last new build changed (nova_host_kit::changes::ChangeSummary). */
export type ChangeSummary = {
  from: string;
  to: string;
  /** Names of the parameters only the new build has. */
  added: string[];
  /** Names of the old build's parameters found nowhere in the new one. */
  removed: string[];
  /** Parameters matched under a new name. */
  renamed: { from: string; to: string }[];
  /** Parameters found again under a new ID. */
  renumbered: string[];
  /** Matched parameters whose range changed: `[min, max]` before and after, in plain values. */
  ranges: { name: string; from: [number, number]; to: [number, number] }[];
  /** Parameters the rack couldn't match for sure (their macros are flagged). */
  undecided: string[];
  /** Audio channels per bus as `[inputs, outputs]`, if they changed. */
  buses: Change<[number[], number[]]> | null;
  /** Note ports or dialects, if they changed. */
  notes: Change<NotePorts> | null;
  /** The plugin's latency in samples, if it changed. */
  latency: Change<number | null> | null;
  /** The tail in samples (4294967295: endless), if it changed. */
  tail: Change<number | null> | null;
  /** The editor's `[width, height]`, if it changed. */
  editor: Change<[number, number] | null> | null;
  state: StateOutcome;
};

/** A slot's place in the rack, kept in saved state and never reused while the rack lives. */
export type SlotId = number;

/** One step of the chain: a slot, or lanes side by side (each a chain of slots) that add
 * up where they meet. */
export type Step = { slot: SlotId } | { split: SlotId[][] };

/** A place in the chain: a step of its own at that index; into a split's lane (a lane one
 * past the last is a new lane); or in a lane of its own beside a slot. */
export type ChainPosition =
  | { step: number }
  | { lane: { split: number; lane: number; index: number } }
  | { parallelTo: SlotId }
  | { parallelBefore: SlotId };

/** What a slot does in the chain: a source starts the audio (an instrument rack's
 * instruments), a processor takes the audio before it. */
export type SlotRole = "source" | "processor";

/** The fields a slot's status and the rack's status (for the selected slot) share. */
export type SlotFields = {
  state: SlotState;
  /** The build a rollback would load. */
  lastGood: { version: string } | null;
  /** What the hosted build started from. */
  stateOutcome: StateOutcome;
  /** The version the last "what changed" summary is about. */
  changed: string | null;
  /** Why the slot is in standby, if it is. */
  standby: StandbyReason | null;
  /** The other identity the source offers, while the user hasn't decided. */
  offer: SourceOffer | null;
  /** The source and identity the slot follows. */
  bound: { source: string; identity: string } | null;
  /** Follows a source to another identity without asking. */
  autoFollow: boolean;
  plugin: HostedPlugin | null;
  /** A plugin the slot should host but can't (missing, refused, crashed while loading),
   * kept so saving the host's state doesn't lose it; `reason` says why, for the user. */
  placeholder: {
    identifier: string;
    name: string;
    vendor: string;
    format: string;
    path: string;
    reason: string;
  } | null;
  /** How the hosted plugin's helper process ended, while it is down. */
  crash: string | null;
  /** The last thing that went wrong, for the slot's status light. */
  error: string | null;
  /** Watching is on: the slot follows new builds of the hosted plugin's bundle. */
  watch: boolean;
  /** The file or bundle watched. */
  watching: string | null;
  /** How many builds the watched bundle has had, counting the first scan as 1. */
  build: number | null;
  /** Sources may not switch the plugin. */
  pinned: boolean;
  isolation: Isolation;
  /** The user may change where the hosted plugin runs; false when the product decides. */
  isolationChoice: boolean;
  /** The hosted plugin's main input or output has another layout than the slot's (it
   * refused the slot's), so the routing converts between them. */
  adapted: boolean;
  /** The plugin the user picked, while it loads; the current one plays until it is in. */
  loading: LoadingPlugin | null;
  /** The preset loaded last, until the plugin changes. */
  preset: string | null;
};

/** One slot of the rack's chain. */
export type SlotStatus = SlotFields & {
  id: SlotId;
  role: SlotRole;
  /** False while a slot added to the chain loads its first plugin: it isn't in the
   * topology yet, and goes if the load fails. */
  placed: boolean;
  /** The user bypassed it. */
  bypass: boolean;
  /** The user soloed it. */
  solo: boolean;
  /** The plugin's share of the slot's output, 0 to 1. */
  mix: number;
  /** It is bypassed: by the user, the rack's bypass, or another slot's solo. */
  bypassed: boolean;
  /** Its lane is left out of its split (beside a soloed lane, or past the first while the
   * rack is bypassed). */
  muted: boolean;
};

/** An item of a context menu, as the host sends it. */
export type MenuItem =
  | { Entry: { label: string; enabled: boolean; action: number } }
  | { Check: { label: string; enabled: boolean; checked: boolean; action: number } }
  | "Separator"
  | { Submenu: { label: string; enabled: boolean; items: MenuItem[] } }
  | { Title: { title: string; enabled: boolean } };

/** What a context menu is for: the plugin as a whole, or one of its parameters. */
export type ContextMenuTarget = "Global" | { Param: number };

/** A context menu a hosted plugin asked the rack to show: the rack's items and the
 * plugin's own. */
export type PopupMenuStatus = {
  slot: SlotId;
  target: ContextMenuTarget;
  host: MenuItem[];
  plugin: MenuItem[];
  /** Where across the plugin's embedded editor it was asked for, in the editor's units
   * (points on macOS, pixels elsewhere); `null` when its editor floats. */
  x?: number | null;
};

/** What the user did with a context menu: picked a rack item or a plugin item (by the
 * action the menu gives it), or closed it. */
export type MenuChoice = { Host: number } | { Plugin: number } | "Dismissed";

/** A MIDI controller bound to a macro. */
export type MidiBinding = { channel: number; controller: number; index: number };

/** The slot, the hosted plugin and the rack's settings, as the plugin last reported them. */
export type RackStatus = {
  /** A context menu a plugin asked for, to show until the user picks from it. */
  menu?: PopupMenuStatus | null;
  /** The macro the next MIDI controller that moves will drive. */
  learning?: number | null;
  /** The MIDI controllers bound to macros. */
  midi?: MidiBinding[];
  /** The chain, step by step. */
  topology?: Step[];
  /** The slot the editor shows, whose fields the status repeats at its top level. */
  selected?: SlotId | null;
  /** Every slot, in chain order, then any still loading their first plugin. */
  slots?: SlotStatus[];
  /** Why the last slot added to the chain didn't load (the slot went with it). */
  chainError?: string | null;
  state: SlotState;
  /** The build a rollback would load. */
  lastGood: { version: string } | null;
  /** What the hosted build started from. */
  stateOutcome: StateOutcome;
  /** The version the last "what changed" summary is about. */
  changed: string | null;
  /** Why the slot is in standby, if it is. */
  standby: StandbyReason | null;
  /** The other identity the source offers, while the user hasn't decided. */
  offer: SourceOffer | null;
  /** The source and identity the slot follows. */
  bound: { source: string; identity: string } | null;
  /** Follows a source to another identity without asking. */
  autoFollow: boolean;
  plugin: HostedPlugin | null;
  /** A plugin the slot should host but can't (missing, refused, crashed while loading),
   * kept so saving the host's state doesn't lose it; `reason` says why, for the user. */
  placeholder: {
    identifier: string;
    name: string;
    vendor: string;
    format: string;
    path: string;
    reason: string;
  } | null;
  /** How the hosted plugin's helper process ended, while it is down. */
  crash: string | null;
  /** The last thing that went wrong, for the strip's status light. */
  error: string | null;
  /** Watching is on: the slot follows new builds of the hosted plugin's bundle. */
  watch: boolean;
  /** The file or bundle watched. */
  watching: string | null;
  /** How many builds the watched bundle has had, counting the first scan as 1. */
  build: number | null;
  /** Sources may not switch the plugin. */
  pinned: boolean;
  isolation: Isolation;
  /** The user may change where the hosted plugin runs; false when the product decides. */
  isolationChoice: boolean;
  editorWindow: EditorWindow;
  /** The user may change where plugin windows show; false when the product decides. */
  editorWindowChoice: boolean;
  latencyMode: LatencyMode;
  bypass: boolean;
  /** The latency the rack reports to its host, in samples, as of its last activation. */
  latency: number;
  /** The latency the slot would report, in samples: when it differs from `latency`, it
   * takes effect once the host restarts the rack. */
  pendingLatency: number;
  /** A product's badge for the strip (a product name, "Trial"). */
  badge: string | null;
  /** The hosted plugin's main input or output has another layout than the rack's (it
   * refused the rack's), so the routing converts between them. */
  adapted: boolean;
  /** Notes or MIDI went through since the last status. */
  notes: boolean;
  /** The installed plugins' current or last scan. */
  scan: ScanProgress;
  /** The plugin the user picked, while it loads; the current one plays until it is in. */
  loading: LoadingPlugin | null;
  /** The preset loaded last, until the plugin changes. */
  preset: string | null;
  /** The rack's editor window, while it is open (macOS only): its size, whether a drawer
   * covers the hosted editor, and why the hosted plugin's editor didn't open. */
  editor: { width: number; height: number; drawer: boolean; error: string | null } | null;
};

/** What the rack is: its name, kind, macros and buses. */
export type RackInfo = {
  name: string;
  /** What the rack stands in for: an effect, an instrument or a MIDI effect. */
  kind: "effect" | "instrument" | "note-effect";
  /** The rack has audio buses (a MIDI effect has none). */
  audio: boolean;
  macros: number;
  /** A product's badge for the strip (a product name, "Trial"). */
  badge: string | null;
  /** The input buses at the layouts the host chose, main first (an instrument has no main
   * input). */
  inputs: BusShape[];
  /** The output buses, main first. */
  outputs: BusShape[];
};

/** One audio bus: how many channels it has and what they carry. */
export type BusShape = {
  /** The rack's name for its own bus (`Input`, `Sidechain 2`, `Aux 5`); absent for the
   * hosted plugin's buses. */
  name?: string;
  channels: number;
  /** What the channels carry: speakers (`surround`, with `positions`), ambisonic components
   * (ACN order, SN3D), or a count alone (`channels`). */
  kind: "mono" | "stereo" | "surround" | "ambisonic" | "channels";
  /** Each channel's CLAP speaker position, for a surround bus; else `null`. */
  positions: readonly number[] | null;
};

/** Why a macro needs a look after a new build: the rack couldn't tell which parameter it is
 * now (it drives nothing until settled), or its value didn't fit a changed range. */
export type MacroFlag =
  | {
      kind: "ambiguous";
      why: "shared-name" | "shape-changed" | "contested";
      candidates: { paramId: number; name: string }[];
    }
  | { kind: "clamped"; from: number; to: number };

/** One macro and the hosted parameter it drives. */
export type MacroInfo = {
  /** Its position in the bank, from 0. */
  index: number;
  /** The name hosts show: `3: Cutoff` when mapped, `Macro 3` when not. */
  name: string;
  /** Its value, 0 to 1. */
  value: number;
  /** The slot whose plugin it drives; `null` when unmapped. */
  slot?: SlotId | null;
  /** The hosted parameter's ID, as last matched; `null` when unmapped. */
  paramId: number | null;
  /** The hosted parameter's name, as last matched; `null` when unmapped. */
  paramName: string | null;
  /** The hosted plugin has the parameter. False when unmapped, or while it has no parameter
   * like it (removed, or ambiguous): the mapping is kept and comes back if the parameter
   * does. */
  present: boolean;
  /** Why the user should look at this mapping, if they should. */
  flag: MacroFlag | null;
};

/** A hosted parameter a macro can drive: not hidden, not read-only, with a range. */
export type MappableParam = {
  id: number;
  name: string;
  /** Its group path, names separated by `/` (`Oscillator/Filter`). */
  module: string;
};

/** The macros, the hosted parameters they can drive, and the rack's own items for a
 * parameter (map to a macro, learn MIDI, remove the mapping), as a plugin's context menu
 * has them; run one with `client.paramAction`. */
export type MacroList = {
  macros: MacroInfo[];
  params: MappableParam[];
  paramMenu?: MenuItem[];
};

/** Gains from `inputs` channels to `outputs` channels: output `o` is the sum over `i` of
 * input `i` times its gain. */
export type ChannelMatrix = {
  inputs: number;
  outputs: number;
  /** A row per output, a column per input (see `matrixGain`). */
  gains: number[];
};

/** The routing matrices around the hosted plugin and the buses they connect. */
export type MatrixInfo = {
  /** The matrix from the rack's inputs to the plugin's: the user's or the default; `null`
   * without a plugin, or for a plugin with no inputs. */
  input: ChannelMatrix | null;
  /** The matrix from the plugin's outputs to the rack's: the user's or the default; `null`
   * without a plugin. */
  output: ChannelMatrix | null;
  inputCustom: boolean;
  outputCustom: boolean;
  /** The rack's input buses, main first. */
  rackInputs: BusShape[];
  /** The rack's output buses, main first. */
  rackOutputs: BusShape[];
  /** The hosted plugin's input buses, main first (empty until known). */
  pluginInputs: BusShape[];
  /** The hosted plugin's output buses, main first (empty until known). */
  pluginOutputs: BusShape[];
};

/** One line of the diagnostics log. */
export type LogEntry = {
  /** Milliseconds since the log started. */
  atMs: number;
  /** `info` is routine, `warning` means the plugin plays on despite a problem, `error` that
   * it stopped or couldn't load. */
  level: "info" | "warning" | "error";
  /** The event, for the user. */
  message: string;
};

/** Everything the diagnostics panel shows about the hosted plugin. */
export type Diagnostics = {
  /** The hosted plugin's name; empty when nothing is hosted. */
  name: string;
  /** Its format's name (`CLAP`, `VST3`, `AU`). */
  format: string;
  /** Its version, as its source names it. */
  version: string;
  isolation: string;
  /** The helper process's ID, out of process. */
  processId: number | null;
  /** The plugin's own latency in samples (0 while inactive). */
  latency: number;
  /** What the rack reports to its own host, in samples (with any padding). */
  reportedLatency: number;
  /** The plugin's tail, as text (`Samples(4800)`, `Infinite`); `null` when it doesn't say. */
  tail: string | null;
  /** Channels per audio input bus, main first. */
  inputs: number[];
  /** Channels per audio output bus, main first. */
  outputs: number[];
  midiInput: boolean;
  params: number;
  /** Processing load since the last reading: time processing over the audio's duration
   * (0.25: a quarter of real time), on average and in the worst block, and blocks
   * processed. */
  load: { average: number; peak: number; blocks: number };
  /** Callbacks the plugin made from a thread its format doesn't allow (in-process CLAP,
   * debug builds). */
  threadViolations: number;
  /** Out of process: blocks the helper answered late, and blocks skipped, in this
   * activation. */
  dropouts: [number, number];
  /** How long the last load's steps took, in milliseconds: loading the plugin, its state,
   * activating it, and from the request to audio running through it. */
  timings: { loadMs: number; stateMs: number; activateMs: number; totalMs: number };
  /** The newest events, oldest first. */
  log: LogEntry[];
};

/** The gain a matrix sends from `input` to `output`. */
export function matrixGain(matrix: ChannelMatrix, input: number, output: number): number {
  return matrix.gains[output * matrix.inputs + input] ?? 0;
}

/** A copy of `matrix` with one gain changed. */
export function withGain(matrix: ChannelMatrix, input: number, output: number, gain: number): ChannelMatrix {
  const gains = matrix.gains.slice();
  gains[output * matrix.inputs + input] = gain;
  return { ...matrix, gains };
}
