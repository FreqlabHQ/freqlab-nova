// The settings page's commands, over the WebView's wxp bridge. Tests pass their own
// `StandaloneClient`.
import { createFrontendRuntime } from "@freqlab/nova-frontend-runtime";

import type {
  PortChoice,
  SetAudioRequest,
  SetMidiRequest,
  SetMuteInputRequest,
  SetTransportRequest,
  StandaloneState,
} from "./state";

export type StandaloneClient = {
  getState(): Promise<StandaloneState>;
  setAudio(request: SetAudioRequest): Promise<StandaloneState>;
  setMidi(request: SetMidiRequest): Promise<StandaloneState>;
  setTransport(request: SetTransportRequest): Promise<StandaloneState>;
  setMuteInput(request: SetMuteInputRequest): Promise<StandaloneState>;
  requestMicrophone(): Promise<StandaloneState>;
  choosePort(choice: PortChoice): Promise<StandaloneState>;
};

type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

function bridgeInvoke(): Invoke {
  const runtime = createFrontendRuntime();
  return (command, args) => runtime.invoke(command, args);
}

/** A client over `invoke` (the wxp bridge by default). Arguments go under `request`, where
 * the Rust commands read them. */
export function createStandaloneClient(invoke: Invoke = bridgeInvoke()): StandaloneClient {
  return {
    getState: () => invoke("standalone_get_state"),
    setAudio: (request) => invoke("standalone_set_audio", { request }),
    setMidi: (request) => invoke("standalone_set_midi", { request }),
    setTransport: (request) => invoke("standalone_set_transport", { request }),
    setMuteInput: (request) => invoke("standalone_set_mute_input", { request }),
    requestMicrophone: () => invoke("standalone_request_microphone"),
    choosePort: (request) => invoke("standalone_choose_port", { request }),
  };
}
