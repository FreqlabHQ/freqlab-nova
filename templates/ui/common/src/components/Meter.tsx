// Hidden when the window is near its narrowest.
import { Meter as LevelMeter } from "@freqlab/nova-react";

export function Meter() {
  return (
    <span className="nova-hide-compact">
      <LevelMeter signal="output.peak" />
    </span>
  );
}
