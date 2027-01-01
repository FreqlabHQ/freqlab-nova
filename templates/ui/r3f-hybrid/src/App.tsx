// DOM controls over an R3F scene, so knobs and text entry work whatever the GPU does.
// three.js loads after the controls are usable.
import type { PluginInfo } from "@freqlab/nova-core";
import {
  Glyph,
  ParamPanel,
  ResizeHandle,
  ZoomMenu,
  oneOf,
  useEditorState,
  usePluginInfo,
  useVersionLabel,
} from "@freqlab/nova-react";
import { Suspense, lazy } from "react";

import { Controls } from "./components/Controls";
import { Keys } from "./components/Keys";
import { Meter } from "./components/Meter";
import { Quality } from "./components/Quality";
import { plugin } from "./nova.generated";

// Widened: the generated `plugin` is an exact type, and this file serves every kind.
const declared: PluginInfo = plugin;

const Scene = lazy(() => import("./components/Scene"));

const asView = oneOf(["scene", "params"]);

export function App() {
  const { plugin: hello } = usePluginInfo();
  const version = useVersionLabel();
  // Saved with the session, so the editor reopens on the view it was left on.
  const [view, setView] = useEditorState("view", "scene", asView);
  return (
    <div className="nova-editor">
      <header className="nova-topbar">
        <Glyph />
        {/* Under 700 px the glyph stands in for the name, so the controls keep their room. */}
        <span className="nova-product nova-hide-narrow">{hello?.name ?? declared.name}</span>
        <span className="nova-meta">{version}</span>
        <span className="nova-spacer" />
        <Meter />
        <Quality />
        <ZoomMenu />
        <div className="nova-tabs" role="group" aria-label="View">
          <button type="button" aria-pressed={view === "scene"} onClick={() => setView("scene")}>
            Scene
          </button>
          <button type="button" aria-pressed={view === "params"} onClick={() => setView("params")}>
            Parameters
          </button>
        </div>
      </header>
      {/* The scene stays mounted (paused) in the parameter view, so switching never
          creates a second WebGL context. */}
      <div className="nova-scope stage" hidden={view !== "scene"}>
        <Suspense fallback={<div className="nova-scope-label">Loading scene…</div>}>
          <Scene paused={view !== "scene"} />
        </Suspense>
        {declared.kind === "instrument" && <Keys />}
      </div>
      {view === "params" && (
        <div className="nova-sheet">
          <ParamPanel />
        </div>
      )}
      <Controls />
      <ResizeHandle />
    </div>
  );
}
