/**
 * The UI half of nova_host_kit: React components for a plugin that hosts plugins.
 *
 * A `<RackProvider>` with a client (`createRackClient` over the plugin's commands; in a
 * browser, the in-memory rack from `@freqlab/nova-host-kit/mock`), then any of the
 * components: the whole `<RackApp>`, or the browser's parts, the panels, the chain, the
 * context menu and the strip arranged by a product. Import `@freqlab/nova-host-kit/styles.css` for the default look;
 * theme it with the `--nhk-*` custom properties.
 *
 * @packageDocumentation
 */
export { type ControlRect, createRackClient, type Invoke, type RackClient } from "./client";
export {
  type RackContextValue,
  type RackDataOptions,
  RackProvider,
  useCatalog,
  useRack,
  useRackData,
  useRackFailure,
  useRackInfo,
  useRackStatus,
} from "./context";
export type { RackSession, RackState } from "./store";
export {
  LoadButton,
  PluginBrowser,
  PluginDetails,
  PluginFilters,
  PluginList,
  PluginSearch,
  ScanStatus,
} from "./browser";
export { type AddToChain, ChainView } from "./chain";
export { ContextMenu, RackMenu, type ShownMenu } from "./menu";
export { HostedParams, paramLabel } from "./params";
export {
  BuildChanges,
  busChannelLabels,
  changeLines,
  controllerText,
  DiagnosticsPanel,
  FlaggedMappings,
  flagText,
  MacroMapper,
  MatrixGrid,
  RoutingMatrix,
  stateText,
} from "./panels";
export { PresetBrowser } from "./presets";
export {
  Drawer,
  type DrawerName,
  EditorArea,
  RackApp,
  RackSettings,
  RackStrip,
  SourceActions,
  standbyText,
  statusLevel,
} from "./rack";
export type {
  CatalogEntry,
  CatalogFailure,
  BusShape,
  ChainPosition,
  CatalogQuery,
  CatalogResult,
  Change,
  ChangeSummary,
  ChannelMatrix,
  ContextMenuTarget,
  Diagnostics,
  EditorWindow,
  HostedPlugin,
  Isolation,
  Kind,
  LatencyMode,
  LayoutClass,
  LoadingPlugin,
  LogEntry,
  MacroFlag,
  MacroInfo,
  MacroList,
  MappableParam,
  MatrixInfo,
  MenuChoice,
  MenuItem,
  MidiBinding,
  NotePorts,
  PluginPreset,
  PopupMenuStatus,
  PresetList,
  PresetRef,
  RackInfo,
  RackStatus,
  ScanProgress,
  ScanningFile,
  SlotFields,
  SlotId,
  SlotRole,
  SlotState,
  SlotStatus,
  SourceOffer,
  StandbyReason,
  StateOutcome,
  Step,
} from "./types";
export { matrixGain, withGain } from "./types";
