// The AudioWorklet processor of a Nova WAM (./wam.ts), as source text: the WAM SDK's
// `WamProcessor` with the plugin's DSP inside, using ./web-worklet.ts's calls into it.
import { WORKLET_PLUGIN_METHODS } from "./web-worklet";

/** The processor a WAM registers as `moduleId`, on top of the SDK's WamProcessor in that
 * module's scope. */
export function wamProcessorSource(moduleId: string): string {
  return String.raw`
(() => {
const moduleId = ${JSON.stringify(moduleId)};
const scope = globalThis.webAudioModules.getModuleScope(moduleId);
const { WamProcessor, WamParameterInfo } = scope;

class NovaWamProcessor extends WamProcessor {
  constructor(options) {
    super(options);
    try {
      const { bytes, channels, params } = options.processorOptions;
      this.params = params;
      this.sent = new Float64Array(params.length).fill(NaN);
      this.data = {};
      this.alive = false;
      this.load(bytes, channels);
      this.alive = true;
    } catch (error) {
      this.port.postMessage({ nova: "error", text: String(error && error.message || error) });
      return;
    }
    // The SDK injects its worklet classes as stringified functions: a bundler that lowered
    // their class fields into helpers (esbuild's __publicField, at targets below ES2022)
    // breaks them, and they never register.
    const missing = ["WamParameter", "WamParameterInfo", "WamParameterInterpolator", "WamEventRingBuffer", "RingBuffer"].filter((name) => typeof scope[name] !== "function");
    if (missing.length) {
      this.alive = false;
      this.port.postMessage({ nova: "error", text: "the WAM SDK's worklet classes didn't load (" + missing.join(", ") + "). Build the page for ES2022 or later (Vite: build.target and optimizeDeps.esbuildOptions.target), so class fields aren't rewritten into helpers the worklet doesn't have." });
    }
  }
${WORKLET_PLUGIN_METHODS}
  _generateWamParameterInfo() {
    const info = {};
    for (const p of this.params) {
      const config = { label: p.name, defaultValue: Math.min(p.max, Math.max(p.min, p.default)) };
      if (p.kind === "bool") Object.assign(config, { type: "boolean" });
      else if (p.kind === "choice") Object.assign(config, { type: "choice", choices: p.choices.slice() });
      else if (p.kind === "int" && Number.isInteger(p.min) && Number.isInteger(p.max))
        Object.assign(config, { type: "int", minValue: p.min, maxValue: p.max, discreteStep: 1, units: p.unit, defaultValue: Math.round(config.defaultValue) });
      else Object.assign(config, { type: "float", minValue: p.min, maxValue: p.max, units: p.unit });
      info[p.key] = new WamParameterInfo(p.key, config);
    }
    return info;
  }

  _onMidi(midiData) {
    const bytes = midiData.bytes;
    if (this.alive && bytes && bytes[0] >= 0x80 && bytes[0] < 0xf0) this.x.nova_web_midi(this.h, bytes[0] | 0, bytes[1] | 0, bytes[2] | 0);
  }

  _getState() {
    const params = {};
    for (const p of this.params) params[p.key] = this._parameterState[p.key] ? this._parameterState[p.key].value : p.default;
    return { params, data: this.data };
  }

  // As the plugin loads a state: every parameter from it or at its default (bypass
  // untouched), and its data or none. _process tells the editors the parameters, setData
  // the data.
  _setState(state) {
    if (!state) return;
    for (const p of this.params) {
      if (p.bypass) continue;
      const value = state.params && state.params[p.key];
      this._setParameterValue({ id: p.key, value: typeof value === "number" ? value : p.default, normalized: false }, false);
    }
    const data = state.data;
    this.setData(data && typeof data === "object" && !Array.isArray(data) ? data : {});
  }

  // Plugin data from a restored state or from an editor (then with its token). Data the
  // plugin refuses changes nothing; what it accepts is kept for getState and posted, under
  // the token it came with, so every editor but the one that set it follows.
  setData(data, editor) {
    if (this.alive) {
      // UTF-8 without TextEncoder, which some browsers' worklet scope lacks.
      const binary = unescape(encodeURIComponent(JSON.stringify(data)));
      if (!this.sendData(Uint8Array.from(binary, (char) => char.charCodeAt(0)))) {
        this.port.postMessage({ nova: "error", text: "plugin data isn't a JSON object" });
        return;
      }
    }
    this.data = data;
    this.port.postMessage({ nova: "data", data, editor });
  }

  // A value an editor set: applied at once, where a host's waits for the next render, and
  // posted under the editor's token, so that editor knows the change for its own and any
  // other editor follows it.
  setParamFromEditor(id, value, editor) {
    const i = this.params.findIndex((p) => p.id === id);
    if (i < 0) return;
    this._setParameterValue({ id: this.params[i].key, value, normalized: false }, true);
    this.sent[i] = value;
    if (this.alive) this.x.nova_web_set_param(this.h, id >>> 0, value);
    this.port.postMessage({ nova: "params", values: [[id, value]], editor });
  }

  async _onMessage(message) {
    const data = message.data;
    if (data && data.nova === "param") {
      this.setParamFromEditor(data.id, data.value, data.editor);
    } else if (data && data.nova === "data") {
      this.setData(data.data, data.editor);
    } else if (data && data.nova === "message" && this.alive) {
      this.sendMessage(data.tag, data.values);
    } else if (data && data.nova === "bytes" && this.alive) {
      const refused = this.sendBytes(data.tag, data.id, data.bytes);
      if (refused) this.port.postMessage({ nova: "error", text: refused });
    } else {
      return super._onMessage(message);
    }
  }

  _process(startSample, endSample, inputs, outputs) {
    if (!this.alive) return;
    let changed = null;
    for (let i = 0; i < this.params.length; i += 1) {
      const p = this.params[i];
      const state = this._parameterState[p.key];
      if (state && state.value !== this.sent[i]) {
        this.sent[i] = state.value;
        this.x.nova_web_set_param(this.h, p.id >>> 0, state.value);
        (changed || (changed = [])).push([p.id, state.value]);
      }
    }
    // Editors follow the host's changes (automation, setState).
    if (changed) this.port.postMessage({ nova: "params", values: changed });
    this.render(inputs[0] || [], outputs[0] || [], startSample, endSample);
    const events = this.takeEvents();
    if (events) this.port.postMessage({ nova: "events", bytes: events }, [events]);
    const batch = this.takeBatch();
    if (batch) this.port.postMessage({ nova: "batch", bytes: batch }, [batch]);
  }
}

registerProcessor(moduleId, NovaWamProcessor);
})();
`;
}
