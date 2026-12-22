// Basic 2D spectrum, shown when WebGL2 is unavailable or the context is lost. Drawn on each
// new spectrum frame through Nova's shared frame loop, which pauses while the editor is
// hidden.
import { useFittedCanvas, useSignalFrame } from "@freqlab/nova-react";

const BACKGROUND = "#161A23";
const BARS = "#ABB0BA";

export function Fallback2D() {
  const { ref: canvas, fit } = useFittedCanvas();
  useSignalFrame("output.spectrum", ({ data }) => {
    const element = fit();
    const context = element?.getContext("2d");
    if (!element || !context) return;
    const { width, height } = element;
    context.fillStyle = BACKGROUND;
    context.fillRect(0, 0, width, height);
    context.fillStyle = BARS;
    const barWidth = width / Math.max(1, data.length);
    for (let index = 0; index < data.length; index += 1) {
      const barHeight = (data[index] ?? 0) * height * 0.8;
      context.fillRect(index * barWidth, height - barHeight, Math.max(1, barWidth), barHeight);
    }
  });
  return (
    <div className="fallback">
      <canvas ref={canvas} className="fallback-canvas" />
      <div className="fallback-reason">WebGL unavailable: 2D view</div>
    </div>
  );
}
