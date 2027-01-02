// The whole editor is one R3F scene, controls included. The top bar keeps the quality
// switch, a zoom menu and a parameter view, which is also the fallback when WebGL is
// unavailable.
import type { PluginInfo } from "@freqlab/nova-core";
import { Glyph, ParamPanel, ResizeHandle, ZoomMenu, oneOf, useEditorState, usePluginInfo } from "@freqlab/nova-react";
import { Suspense, lazy, useState } from "react";

import { Keys } from "./components/Keys";
import { Quality } from "./components/Quality";
import { plugin } from "./nova.generated";

// Widened: the generated `plugin` is an exact type, and this file serves every kind.
const declared: PluginInfo = plugin;

const World = lazy(() => import("./components/World"));

const asView = oneOf(["world", "params"]);

export function App() {
  const { plugin: hello } = usePluginInfo();
  // Saved with the session, so the editor reopens on the view it was left on. Falling back
  // to the parameters without WebGL isn't saved: the next machine may have it.
  const [chosen, setChosen] = useEditorState("view", "world", asView);
  const [fellBack, setFellBack] = useState(false);
  const view = fellBack ? "params" : chosen;
  const setView = (next: typeof chosen) => {
    setFellBack(false);
    setChosen(next);
  };
  return (
    <div className="nova-editor">
      <header className="nova-topbar">
        <Glyph />
        {/* Under 700 px the glyph stands in for the name, so the controls keep their room. */}
        <span className="nova-product nova-hide-narrow">{hello?.name ?? declared.name}</span>
        <span className="nova-spacer" />
        <Quality />
        <ZoomMenu />
        <div className="nova-tabs" role="group" aria-label="View">
          <button type="button" aria-pressed={view === "world"} onClick={() => setView("world")}>
            World
          </button>
          <button type="button" aria-pressed={view === "params"} onClick={() => setView("params")}>
            Parameters
          </button>
        </div>
      </header>
      <div className="nova-scope stage" hidden={view !== "world"}>
        <Suspense fallback={<div className="nova-scope-label">Loading…</div>}>
          <World paused={view !== "world"} onFallback={() => setFellBack(true)} />
        </Suspense>
        {declared.kind === "instrument" && <Keys />}
      </div>
      {view === "params" && (
        <div className="nova-sheet">
          <ParamPanel />
        </div>
      )}
      <ResizeHandle />
    </div>
  );
}
