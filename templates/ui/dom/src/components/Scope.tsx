import { Scope as Waveform } from "@freqlab/nova-react";

export function Scope() {
  return <Waveform signal="output.waveform" />;
}
