// The AudioWorklet processor for the web build, as source text: the engine loads it from
// a Blob URL, so a page needs no separate worklet file. It runs the plugin's DSP compiled
// to WebAssembly through the `nova_web_*` ABI (crates/nova_plugin/src/web.rs).
//
// Plain JavaScript on purpose: it runs in the AudioWorkletGlobalScope, not through the
// page's bundler.

import { MAX_PAYLOAD_BYTES } from "./payload";

export const WORKLET_PROCESSOR = "nova-processor";
export const WORKLET_ABI = 4;
/** Frames the plugin's buffers hold (`MAX_BLOCK` in web.rs): longer render quanta run in pieces. */
export const WORKLET_MAX_BLOCK = 1024;

/**
 * What this processor and the WAM's (./wam.ts) both do with the plugin, as class-body
 * source: load it, write messages and data into its memory, render, and take what it
 * produced. The one copy of the `nova_web_*` calling sequence.
 */
export const WORKLET_PLUGIN_METHODS = String.raw`
  // Instantiates the plugin and creates its processor; throws with the reason.
  load(bytes, channels) {
    this.x = new WebAssembly.Instance(new WebAssembly.Module(bytes), {}).exports;
    const abi = this.x.nova_web_abi ? this.x.nova_web_abi() : 0;
    if (abi !== ${WORKLET_ABI}) throw new Error("plugin.wasm has ABI " + abi + ", the page expects ${WORKLET_ABI}");
    this.h = this.x.nova_web_create(sampleRate, channels);
    if (!this.h) throw new Error("plugin.wasm couldn't create a processor");
    this.channels = this.x.nova_web_channels(this.h);
    this.scratch = this.x.nova_web_alloc(64);
    this.memory = null;
  }

  views() {
    // Views detach when WebAssembly memory grows: rebuild them when the buffer changes.
    if (this.memory !== this.x.memory.buffer) {
      this.memory = this.x.memory.buffer;
      this.f32 = new Float32Array(this.memory);
      this.u8 = new Uint8Array(this.memory);
    }
  }

  sendMessage(tag, values) {
    const head = values.slice(0, 8);
    this.views();
    this.f32.set(head, this.scratch >>> 2);
    this.x.nova_web_message(this.h, tag >>> 0, this.scratch, head.length);
  }

  // A binary message (or request) for Dsp::message_bytes. Asking for the buffer may grow
  // memory, so the views are rebuilt after. An answer comes back with a later render's events.
  // The plugin gives no buffer (0) for more than ${MAX_PAYLOAD_BYTES} bytes: nothing is
  // written then, and the reason comes back.
  sendBytes(tag, id, bytes) {
    const at = this.x.nova_web_bytes_buffer(this.h, bytes.length);
    if (!at) return "a binary message of " + bytes.length + " bytes was refused: it carries at most ${MAX_PAYLOAD_BYTES}";
    this.views();
    this.u8.set(bytes, at);
    this.x.nova_web_send_bytes(this.h, tag >>> 0, id >>> 0);
    return "";
  }

  // The plugin data as UTF-8 JSON (the buffer may grow memory, as above), then prepare_data
  // runs. False when the plugin gives no buffer or the bytes aren't a JSON object.
  sendData(bytes) {
    const at = this.x.nova_web_data_buffer(this.h, bytes.length);
    if (!at) return false;
    this.views();
    this.u8.set(bytes, at);
    return Boolean(this.x.nova_web_set_data(this.h));
  }

  // Renders frames start..end of a render quantum. The quantum is 128 today, but browsers
  // may offer others: never more at a time than the plugin's buffers hold.
  render(input, output, start, end) {
    for (let offset = start; offset < end; offset += ${WORKLET_MAX_BLOCK}) {
      const count = Math.min(${WORKLET_MAX_BLOCK}, end - offset);
      this.views();
      for (let channel = 0; channel < this.channels; channel += 1) {
        const at = this.x.nova_web_channel(this.h, channel) >>> 2;
        const source = input[channel];
        if (source && source.length >= offset + count) this.f32.set(source.subarray(offset, offset + count), at);
        else this.f32.fill(0, at, at + count);
      }
      this.x.nova_web_process(this.h, count);
      this.views();
      for (let channel = 0; channel < output.length; channel += 1) {
        if (channel < this.channels) {
          const at = this.x.nova_web_channel(this.h, channel) >>> 2;
          output[channel].set(this.f32.subarray(at, at + count), offset);
        } else {
          output[channel].fill(0, offset, offset + count);
        }
      }
    }
  }

  // The signal batch the last render produced (meters, scopes), or null.
  takeBatch() {
    const at = this.x.nova_web_batch(this.h);
    if (!at) return null;
    this.views();
    return this.u8.slice(at, at + this.x.nova_web_batch_len(this.h)).buffer;
  }

  // The event records since the last call (outputs, messages, answers), or null.
  takeEvents() {
    const length = this.x.nova_web_events_len(this.h);
    if (!length) return null;
    const at = this.x.nova_web_events(this.h);
    this.views();
    const bytes = this.u8.slice(at, at + length).buffer;
    this.x.nova_web_clear_events(this.h);
    return bytes;
  }
`;

export const WORKLET_SOURCE = String.raw`
class NovaProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    const { bytes, channels } = options.processorOptions;
    this.alive = false;
    try {
      this.load(bytes, channels);
      this.alive = true;
      this.port.postMessage({ type: "ready", channels: this.channels });
    } catch (error) {
      this.port.postMessage({ type: "error", message: String(error && error.message || error) });
    }
    this.port.onmessage = (event) => this.receive(event.data);
  }
${WORKLET_PLUGIN_METHODS}
  receive(message) {
    if (!this.alive) return;
    switch (message.type) {
      case "param":
        this.x.nova_web_set_param(this.h, message.id >>> 0, message.value);
        break;
      case "midi":
        this.x.nova_web_midi(this.h, message.data[0] | 0, message.data[1] | 0, message.data[2] | 0);
        break;
      case "message":
        this.sendMessage(message.tag, message.values);
        break;
      case "bytes": {
        const refused = this.sendBytes(message.tag, message.id, message.bytes);
        if (refused) this.port.postMessage({ type: "error", message: refused });
        break;
      }
      case "data":
        if (!this.sendData(message.bytes)) this.port.postMessage({ type: "error", message: "plugin data isn't a JSON object" });
        break;
      case "dispose":
        this.x.nova_web_destroy(this.h);
        this.alive = false;
        break;
    }
  }

  process(inputs, outputs) {
    if (!this.alive) return false;
    const output = outputs[0] || [];
    this.render(inputs[0] || [], output, 0, output.length ? output[0].length : 128);
    const batch = this.takeBatch();
    if (batch) this.port.postMessage({ type: "batch", bytes: batch }, [batch]);
    const events = this.takeEvents();
    if (events) this.port.postMessage({ type: "events", bytes: events }, [events]);
    return true;
  }
}

registerProcessor("${WORKLET_PROCESSOR}", NovaProcessor);
`;
