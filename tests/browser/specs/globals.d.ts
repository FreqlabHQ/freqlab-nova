// What the pages under test put on `window` for these specs: Nova's own hooks (declared by
// nova-react, repeated here because the specs don't import it) and the WAM host page's
// (tests/browser/wam/main.ts).
import type { NovaClient } from "@freqlab/nova-core";
import type { BrowserEngine, WebEngine } from "@freqlab/nova-core/browser";
import type { defineNovaWam, NovaWamState } from "@freqlab/nova-core/wam";

/** A Nova WebAudioModule instance, as a WAM host holds it. */
type NovaWam = InstanceType<ReturnType<typeof defineNovaWam>>;

declare global {
  interface Window {
    __nova?: NovaClient;
    __novaEngine?: WebEngine;
    __novaHostKeys?: string[];
    hostGain: (state?: NovaWamState) => Promise<{
      descriptor: NovaWam["descriptor"];
      parameterInfo: Awaited<ReturnType<NovaWam["audioNode"]["getParameterInfo"]>>;
    }>;
    hostSynth: () => Promise<void>;
    hostPackaged: () => Promise<{ descriptor: NovaWam["descriptor"] }>;
    /** The instance the last `host…` call made: its level, and (the Synth) an editor's engine. */
    hosted?: { wam: NovaWam; peak: () => number; engine?: BrowserEngine };
  }
}
