// HTML, CSS and a 2D canvas; no WebGL.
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

import { Controls } from "./components/Controls";
import { Keys } from "./components/Keys";
import { Meter } from "./components/Meter";
import { Scope } from "./components/Scope";
import { plugin } from "./nova.generated";

// Widened: the generated `plugin` is an exact type, and this file serves every kind.
const declared: PluginInfo = plugin;

const asView = oneOf(["main", "params"]);

export function App() {
  const { plugin: hello } = usePluginInfo();
  const version = useVersionLabel();
  // Saved with the session, so the editor reopens on the view it was left on.
  const [view, setView] = useEditorState("view", "main", asView);
  return (
    <div className="nova-editor">
      <header className="nova-topbar">
        <Glyph />
        {/* Under 700 px the glyph stands in for the name, so the controls keep their room. */}
        <span className="nova-product nova-hide-narrow">{hello?.name ?? declared.name}</span>
        <span className="nova-meta">{version}</span>
        <span className="nova-spacer" />
        <Meter />
        <ZoomMenu />
        <div className="nova-tabs" role="group" aria-label="View">
          <button type="button" aria-pressed={view === "main"} onClick={() => setView("main")}>
            Main
          </button>
          <button type="button" aria-pressed={view === "params"} onClick={() => setView("params")}>
            Parameters
          </button>
        </div>
      </header>
      {view === "main" ? (
        <div className="nova-scope stage">
          <Scope />
          {declared.kind === "instrument" && <Keys />}
        </div>
      ) : (
        <div className="nova-sheet">
          <ParamPanel />
        </div>
      )}
      <Controls />
      <ResizeHandle />
    </div>
  );
}
