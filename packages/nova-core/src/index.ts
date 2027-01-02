/**
 * Parameters, gestures, signals and host calls for a Nova editor, with no React.
 *
 * What an editor needs inside a plugin. The browser mode, the web build's engine and
 * recordings are in `@freqlab/nova-core/browser`, so a plugin's editor doesn't load them;
 * the Web Audio Module wrapper is in `@freqlab/nova-core/wam`; the signal wire format, for
 * tests and tools, is in `@freqlab/nova-core/testing`.
 *
 * @packageDocumentation
 */
export { fnv1a32, paramId } from "./ids";
export {
  NOTE_FIELDS,
  NOTE_KEYS,
  SignalRegistry,
  signalFrameLength,
  type SignalBuffer,
  type SignalEncoding,
  type SignalKind,
} from "./signals";
export {
  clampPlain,
  controlPosition,
  denormalize,
  formatValue,
  isStepped,
  normalize,
  noteName,
  parseText,
  type ParamKind,
  type ParamSpec,
  type ParamTaper,
} from "./params";
export type {
  BusConfigState,
  CpuLoad,
  GeneratedBindings,
  HelloResponse,
  KeyboardMode,
  NovaRegister,
  ParamIndication,
  ParamMenuItem,
  ParamPayload,
  PluginInfo,
  PluginKind,
  PresetDecl,
  ProcessorFault,
  PushMessage,
  RegisteredParamArrayKey,
  RegisteredParamKey,
  RegisteredSignalKey,
  SignalDecl,
  SignalStats,
  TrackInfo,
  UiLayout,
  UiOption,
} from "./types";
export {
  copyParamValues,
  editableParams,
  randomizeParams,
  resetParams,
  type ParamSelection,
  type RandomizeOptions,
} from "./bulk";
export { easing, lerp, powCurve, type Easing, type EasingName } from "./easing";
export {
  connectNova,
  isNativeHost,
  MAX_PAYLOAD_BYTES,
  type BytesPayload,
  type ClientMode,
  type ConnectOptions,
  type ControlBox,
  type FileDialogOptions,
  type FileDrop,
  type FileDropOptions,
  type FrameCallback,
  type Frameloop,
  type HiddenParams,
  type MidiMap,
  type NovaClient,
  type NovaState,
  type ParamState,
  type ParamKey,
  type SignalKey,
  type EditHistory,
  type UndoableAction,
  type UserPreset,
} from "./client";
export { reconcile } from "./reconcile";
export { reportAs, reportFailure } from "./report";
export { keyReachesPage, matchesChord, type ChordEvent, type KeyRouting } from "./keys";
export { REDUCED_MOTION_QUERY, isSoftwareRenderer, prefersReducedMotion, webglRenderer } from "./gpu";
export {
  SURROUND_LAYOUTS,
  channelAbbreviation,
  channelLabels,
  channelName,
  channelNames,
  channelTypes,
  type ChannelType,
} from "./channels";
