// Test panel: keyboard switch, the last key the page saw, and the numbers testers record.
import { reportFailure, type KeyboardMode, type SignalStats } from "@freqlab/nova-core";
import { useKeyboard, useNova, useSignal } from "@freqlab/nova-react";
import { useQuality, type QualityMode } from "@freqlab/nova-r3f/quality";
import { simulateContextLoss } from "@freqlab/nova-r3f/testing";
import { useEffect, useState } from "react";
import { useStore } from "zustand";

const MODES: { mode: KeyboardMode; label: string }[] = [
  { mode: "host", label: "Host (native)" },
  { mode: "editor", label: "Editor" },
  { mode: "js", label: "JS focus return" },
];
const QUALITIES: QualityMode[] = ["full", "reduced", "still"];

type LastKey = { key: string; type: string; target: string; at: number };

export function Diagnostics() {
  const client = useNova();
  const spectrum = useSignal("output.spectrum");
  const keyboard = useKeyboard();
  const mode = useStore(client.store, (s) => s.keyboardMode);
  const [quality, setQuality] = useQuality();
  const [stats, setStats] = useState<SignalStats | undefined>(undefined);
  const [lastKey, setLastKey] = useState<LastKey | undefined>(undefined);
  const [now, setNow] = useState(() => performance.now());
  const [spectrumFps, setSpectrumFps] = useState(0);

  useEffect(() => {
    const record = (event: KeyboardEvent) => {
      if (event.repeat) return;
      setLastKey({
        key: event.key === " " ? "Space" : event.key,
        type: event.type,
        target: (event.target as Element | null)?.tagName?.toLowerCase() ?? "none",
        at: performance.now(),
      });
    };
    window.addEventListener("keydown", record, { capture: true, passive: true });
    window.addEventListener("keyup", record, { capture: true, passive: true });
    let lastFrames = spectrum.framesReceived;
    // A failed poll keeps the last numbers and the next tick tries again; a run of failures
    // is logged once.
    let failing = false;
    const timer = window.setInterval(() => {
      setNow(performance.now());
      const frames = spectrum.framesReceived;
      setSpectrumFps(frames - lastFrames);
      lastFrames = frames;
      client.signalStats().then(
        (next) => {
          failing = false;
          setStats(next);
        },
        (error: unknown) => {
          if (!failing) reportFailure("nova.signals.stats", error);
          failing = true;
        },
      );
    }, 1000);
    return () => {
      window.removeEventListener("keydown", record, true);
      window.removeEventListener("keyup", record, true);
      window.clearInterval(timer);
    };
  }, [client, spectrum]);

  return (
    <section className="diagnostics" aria-label="Test diagnostics">
      <div className="nova-row">
        <span className="nova-label">Keys</span>
        <div className="nova-tabs" role="group" aria-label="Keyboard routing">
          {MODES.map(({ mode: value, label }) => (
            <button
              key={value}
              type="button"
              aria-pressed={mode === value}
              onClick={() => {
                keyboard.apply(value).catch((error: unknown) => reportFailure("switching the keyboard mode", error));
              }}
            >
              {label}
            </button>
          ))}
        </div>
      </div>
      <div className="nova-row">
        <span className="nova-label">Scene</span>
        <div className="nova-tabs" role="group" aria-label="Scene quality">
          {QUALITIES.map((value) => (
            <button key={value} type="button" aria-pressed={quality === value} onClick={() => setQuality(value)}>
              {value}
            </button>
          ))}
        </div>
      </div>
      <div className="nova-row">
        <span className="nova-label">Last key in page</span>
        <span className="nova-meta">
          {lastKey
            ? `${lastKey.key} ${lastKey.type} on ${lastKey.target}, ${((now - lastKey.at) / 1000).toFixed(0)}s ago`
            : "none yet"}
        </span>
      </div>
      <div className="nova-stats">
        <Stat label="Spectrum frames/s" value={spectrumFps} />
        <Stat label="Encoding" value={stats?.encoding ?? "…"} />
        <Stat label="Analysis" value={stats ? `${stats.stats.meanAnalysisMicros} µs` : "…"} />
        <Stat label="Superseded" value={stats?.stats.superseded ?? "…"} />
        <Stat label="Budget deferrals" value={stats?.stats.budgetDeferred ?? "…"} />
        <Stat label="Send errors" value={stats?.sendErrors ?? "…"} />
      </div>
      <button type="button" className="nova-button" onClick={() => simulateContextLoss()}>
        Simulate WebGL context loss
      </button>
    </section>
  );
}

function Stat({ label, value }: { label: string; value: string | number }) {
  return (
    <div className="nova-stat">
      <div className="nova-stat-value">{value}</div>
      <div className="nova-stat-label">{label}</div>
    </div>
  );
}
