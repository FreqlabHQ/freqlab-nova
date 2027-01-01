// The Nova default layout: a light frame, the scene in a dark scope, controls below.
import {
  Glyph,
  Knob,
  ParamPanel,
  ResizeHandle,
  ZoomMenu,
  oneOf,
  useEditorState,
  usePluginInfo,
  useVersionLabel,
} from "@freqlab/nova-react";
import { Suspense, lazy } from "react";

import { Diagnostics } from "./components/Diagnostics";
import { Files } from "./components/Files";

// Code-split so three.js loads after the controls are usable.
const Scene = lazy(() => import("./components/Scene"));

type View = "scene" | "params" | "test";
const VIEWS: [View, string][] = [
  ["scene", "Scene"],
  ["params", "Parameters"],
  ["test", "Test"],
];
const asView = oneOf(VIEWS.map(([value]) => value));

export function App() {
  const { plugin } = usePluginInfo();
  const version = useVersionLabel();
  // Saved with the session, so the editor reopens on the view it was left on.
  const [view, setView] = useEditorState<View>("view", "scene", asView);
  return (
    <div className="nova-editor">
      <header className="nova-topbar">
        <Glyph />
        <span className="nova-product">{plugin?.name ?? "Nova Gain"}</span>
        <span className="nova-meta brand-version">
          {version}
          {import.meta.env.PROD ? "" : " · debug"}
        </span>
        <span className="nova-spacer" />
        <ZoomMenu />
        <div className="nova-tabs" role="group" aria-label="View">
          {VIEWS.map(([value, label]) => (
            <button key={value} type="button" aria-pressed={view === value} onClick={() => setView(value)}>
              {label}
            </button>
          ))}
        </div>
      </header>
      {/* The scene stays mounted (paused) in other views, so switching views never
          creates a new WebGL context. */}
      <div className="nova-scope scene" hidden={view !== "scene"}>
        <Suspense fallback={<div className="nova-scope-label">Loading scene…</div>}>
          <Scene paused={view !== "scene"} />
        </Suspense>
      </div>
      {view === "params" && (
        <div className="nova-sheet">
          <ParamPanel />
        </div>
      )}
      {view === "test" && (
        <div className="nova-sheet">
          <Files />
          <Diagnostics />
        </div>
      )}
      <footer className="nova-controls">
        <Knob param="gain" label="Gain" />
      </footer>
      <ResizeHandle />
    </div>
  );
}
