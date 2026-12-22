// A minimal WAM 2.0 host for the browser tests: loads Nova plugins' WebAssembly as
// WebAudioModules through the WAM SDK. Each `host…` function leaves its instance on
// `window.hosted`, with a reading of the level it plays at.
import { defineNovaWam, initializeWamHost, wamEngine, type NovaWamState } from "@freqlab/nova-core/wam";
import type { BrowserEngine } from "@freqlab/nova-core/browser";
import * as bindings from "../../../examples/gain/src-gui/src/nova.generated";
import * as synthBindings from "../../../examples/synth/src-gui/src/nova.generated";

type NovaWamClass = ReturnType<typeof defineNovaWam>;
type NovaWam = InstanceType<NovaWamClass>;

type Hosted = {
  wam: NovaWam;
  /** The peak of the last 4096 samples the WAM played. */
  peak: () => number;
  /** The Synth only: an editor's engine on the WAM's node. */
  engine?: BrowserEngine;
};

/** A running context with the WAM host set up in it, and the host's group. */
async function hostContext(): Promise<{ context: AudioContext; groupId: string }> {
  const context = new AudioContext({ sampleRate: 48_000 });
  await context.resume();
  const [groupId] = await initializeWamHost(context);
  return { context, groupId };
}

/** Reads the peak of what `node` plays, over an analyser's window. */
function meter(context: AudioContext, node: AudioNode): () => number {
  const analyser = context.createAnalyser();
  analyser.fftSize = 4096;
  node.connect(analyser);
  const samples = new Float32Array(analyser.fftSize);
  return () => {
    analyser.getFloatTimeDomainData(samples);
    return samples.reduce((max, value) => Math.max(max, Math.abs(value)), 0);
  };
}

/** Plays a 441 Hz sine at 0.5 into `node`. */
function playSine(context: AudioContext, node: AudioNode): void {
  const source = context.createOscillator();
  source.frequency.value = 441;
  const level = context.createGain();
  level.gain.value = 0.5;
  source.connect(level).connect(node);
  source.start();
}

/** Gain, defined in code, playing the sine: new, or from `state`. */
async function hostGain(state?: NovaWamState) {
  const { context, groupId } = await hostContext();
  const Wam = defineNovaWam({ bindings, wasm: "/plugin.wasm", version: "1.0.0" });
  const wam = await Wam.createInstance(groupId, context, state);
  playSine(context, wam.audioNode);
  window.hosted = { wam, peak: meter(context, wam.audioNode) };
  return { descriptor: wam.descriptor, parameterInfo: await wam.audioNode.getParameterInfo() };
}

/** The Synth, defined in code, with an editor's engine on its node to play it from. */
async function hostSynth(): Promise<void> {
  const { context, groupId } = await hostContext();
  const Wam = defineNovaWam({ bindings: synthBindings, wasm: "/synth.wasm" });
  const wam = await Wam.createInstance(groupId, context);
  window.hosted = { wam, peak: meter(context, wam.audioNode), engine: wamEngine(wam.audioNode) };
}

/** The WAM `nova web --wam` packaged (served at /packaged/gain/ by the test), playing the
 * sine, with its GUI mounted. */
async function hostPackaged() {
  const { context, groupId } = await hostContext();
  // A variable, so Vite leaves the import to the browser (the test serves the file).
  const entry = "/packaged/gain/wam.js";
  const { default: Wam }: { default: NovaWamClass } = await import(/* @vite-ignore */ entry);
  const wam = await Wam.createInstance(groupId, context);
  playSine(context, wam.audioNode);
  document.body.appendChild(await wam.createGui());
  window.hosted = { wam, peak: meter(context, wam.audioNode) };
  return { descriptor: wam.descriptor };
}

declare global {
  interface Window {
    hostGain: typeof hostGain;
    hostSynth: typeof hostSynth;
    hostPackaged: typeof hostPackaged;
    hosted?: Hosted;
  }
}
window.hostGain = hostGain;
window.hostSynth = hostSynth;
window.hostPackaged = hostPackaged;
