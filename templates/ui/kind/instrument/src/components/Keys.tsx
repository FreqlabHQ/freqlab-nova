// C3 to C6; lights the notes the plugin is playing.
import { PianoKeyboard } from "@freqlab/nova-react";

export function Keys() {
  return <PianoKeyboard first={48} last={84} signal="notes" />;
}
