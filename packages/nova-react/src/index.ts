/**
 * React bindings for Nova editors: the entry point, a provider, hooks for parameters,
 * signals and session state, host key routing, and controls styled by
 * `@freqlab/nova-theme`.
 *
 * @packageDocumentation
 */
export { NovaProvider, useKeyboard, useNova, type NovaProviderProps } from "./context";
export { useFittedCanvas, type FittedCanvas } from "./canvas";
export { isHostControlClick, PARAM_ATTRIBUTE, paramKeyAt } from "./control-map";
export { useParamDrag, type ParamDragHandlers, type ParamDragOptions } from "./drag";
export {
  type AbSlot,
  type MeterBallistics,
  type ParamActions,
  type ParamHandle,
  type PluginInfoState,
  type SavedValueParser,
  oneOf,
  useABCompare,
  useAnimationFrame,
  useBypass,
  useBytes,
  useEvent,
  useFileDrop,
  useCpuLoad,
  useData,
  useEditorSize,
  useEditorState,
  useEditorVisible,
  useBusConfig,
  useFault,
  useKeyCapture,
  useMessage,
  useMidiInput,
  useNovaReady,
  useParam,
  useParamArray,
  useParamIndication,
  useParamListener,
  useParamModulation,
  useParamRef,
  usePluginInfo,
  usePresets,
  type UserPresetsState,
  useSignal,
  useSignalEnvelope,
  useSignalFrame,
  useSysexInput,
  useTrack,
  useUndo,
  useUserPresets,
  useVersionLabel,
} from "./hooks";
export {
  BUTTON_KEYS,
  CHOICE_KEYS,
  EDITOR_KEYS_CHORD,
  focusKeysFor,
  type KeyboardController,
  SLIDER_KEYS,
  type WantsKeys,
  wantsKeysAttributes,
} from "./keyboard";
export { chordLabel, EditorKeysToggle } from "./EditorKeysToggle";
export { FAULT_BANNER_LABELS, FaultBanner, type FaultBannerLabels, RELOAD_WAIT_MS } from "./FaultBanner";
export { useLatest } from "./latest";
export { ParamPanel, type ParamPanelProps } from "./ParamPanel";
export { Glyph } from "./Glyph";
export { Knob } from "./Knob";
export { PianoKeyboard } from "./PianoKeyboard";
export { PresetBrowser } from "./PresetBrowser";
export { ResizeHandle } from "./ResizeHandle";
export { ZOOM_STEPS, ZoomMenu } from "./ZoomMenu";
export { ABToggle, Choice, Meter, NumberField, Scope, Slider, Toggle, UndoButtons, XYPad } from "./components";
export {
  Filmstrip,
  FilmstripKnob,
  type FilmstripProps,
  FilmstripSlider,
  filmstripFrame,
  filmstripStyle,
  type ImageBox,
  ImageButton,
  type ImageControlProps,
  ImageMeter,
  type ImageSource,
  ImageSwitch,
  imageFor,
  imageUrls,
  NineSlice,
  pickImage,
  preloadImages,
  Skin,
  SkinImage,
  SkinItem,
  type SkinProps,
  skinScale,
  SvgKnob,
  useDevicePixelRatio,
  useImage,
  useSkinScale,
} from "./images";
export { mountNovaEditor, type MountOptions } from "./mount";
export { useReducedMotion } from "./motion";
