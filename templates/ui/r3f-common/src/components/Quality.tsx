// Full, reduced or still rendering, saved with the session. Still redraws only when a
// parameter changes: the lightest option for many open editors.
import { useQuality, type QualityMode } from "@freqlab/nova-r3f/quality";

const MODES: [QualityMode, string][] = [
  ["full", "Full"],
  ["reduced", "Reduced"],
  ["still", "Still"],
];

export function Quality() {
  const [quality, setQuality] = useQuality();
  return (
    <div className="nova-tabs" role="group" aria-label="Quality">
      {MODES.map(([mode, label]) => (
        <button key={mode} type="button" aria-pressed={quality === mode} onClick={() => setQuality(mode)}>
          {label}
        </button>
      ))}
    </div>
  );
}
