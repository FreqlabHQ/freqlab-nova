// Services the host side provides that aren't about plugin state: dialogs, links and
// diagnostics.
import type { FrontendRuntime } from "@freqlab/nova-frontend-runtime";

import type { CpuLoad, SignalStats } from "../types";
import type { NovaClient } from "./types";

export type HostServices = Pick<
  NovaClient,
  "openFile" | "saveFile" | "openUrl" | "revealPath" | "dragFiles" | "cpuLoad" | "signalStats" | "reload"
>;

export function createHostServices(runtime: FrontendRuntime): HostServices {
  return {
    async openFile(options = {}) {
      const response = await runtime.invoke<{ paths: string[] }>("nova.dialog.open", { options });
      return response.paths;
    },
    async saveFile(options = {}) {
      const response = await runtime.invoke<{ path: string | null }>("nova.dialog.save", { options });
      return response.path ?? undefined;
    },
    async openUrl(url) {
      await runtime.invoke("nova.openUrl", { url });
    },
    async revealPath(path) {
      await runtime.invoke("nova.revealPath", { path });
    },
    async dragFiles(paths) {
      await runtime.invoke("nova.dragFiles", { paths: [...paths] });
    },
    async reload() {
      try {
        const response = await runtime.invoke<{ ok: boolean }>("nova.fault.reload");
        return response.ok;
      } catch {
        // No plugin to ask (a closing editor).
        return false;
      }
    },
    cpuLoad: () => runtime.invoke<CpuLoad>("nova.cpuLoad.get"),
    signalStats: () => runtime.invoke<SignalStats>("nova.signals.stats"),
  };
}
