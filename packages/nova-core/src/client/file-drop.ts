// Files dropped on the editor from other apps. While anyone listens, the plugin lets them in;
// the page gets its usual drag events (dragenter, dragover, drop) for them, and each drop's
// paths come from the plugin, which reads them from the system's drag. A drop is delivered
// once both the page's `drop` event and the plugin's paths have arrived.
import type { FrontendRuntime } from "@freqlab/nova-frontend-runtime";

import type { PushMessage } from "../types";
import type { FileDrop, FileDropOptions, NovaClient } from "./types";

/** How long the page's drop event and the plugin's paths wait for each other. */
const PAIRING_MS = 2000;

/** The push this module handles. */
export type FileDropPush = Extract<PushMessage, { type: "fileDrop" }>;

export type FileDrops = {
  readonly api: Pick<NovaClient, "onFileDrop">;
  receive(push: FileDropPush): void;
  dispose(): void;
};

type PageDrop = Omit<FileDrop, "paths"> & { at: number };

/** WebView2's way to hand dropped files to the host, which reads their paths. */
type WebView2 = { postMessageWithAdditionalObjects?: (message: string, objects: FileList) => void };

function isFileDrag(event: DragEvent): boolean {
  return Array.from(event.dataTransfer?.types ?? []).includes("Files");
}

export function createFileDrops(runtime: FrontendRuntime): FileDrops {
  const listeners = new Set<(drop: FileDrop) => void>();
  let pageDrop: PageDrop | null = null;
  let paths: { paths: string[]; at: number } | null = null;

  const deliver = () => {
    const now = performance.now();
    if (pageDrop && now - pageDrop.at > PAIRING_MS) pageDrop = null;
    if (paths && now - paths.at > PAIRING_MS) paths = null;
    if (!pageDrop || !paths) return;
    const drop: FileDrop = { paths: paths.paths, x: pageDrop.x, y: pageDrop.y, target: pageDrop.target };
    pageDrop = null;
    paths = null;
    // Files the plugin doesn't take come as no paths: nothing to deliver.
    if (drop.paths.length === 0) return;
    for (const listener of [...listeners]) listener(drop);
  };

  // Capture phase: before the page's own handlers, which still get the events.
  const onDragOver = (event: DragEvent) => {
    if (!isFileDrag(event)) return;
    // Without it the WebView refuses the drop; the page may still show where it would land.
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
  };
  const onDrop = (event: DragEvent) => {
    if (!isFileDrag(event)) return;
    event.preventDefault();
    pageDrop = { x: event.clientX, y: event.clientY, target: event.target as Element | null, at: performance.now() };
    // Windows: WebView2 gives the host the files' paths this way.
    const webview = (window as { chrome?: { webview?: WebView2 } }).chrome?.webview;
    if (event.dataTransfer?.files.length) {
      webview?.postMessageWithAdditionalObjects?.("nova-file-drop", event.dataTransfer.files);
    }
    deliver();
  };

  const accept = (extensions: readonly string[] | null) =>
    runtime.invoke("nova.fileDrop.accept", { extensions }).catch(() => undefined);

  const api: FileDrops["api"] = {
    onFileDrop(listener: (drop: FileDrop) => void, options: FileDropOptions = {}) {
      if (listeners.size === 0) {
        document.addEventListener("dragover", onDragOver, true);
        document.addEventListener("drop", onDrop, true);
      }
      listeners.add(listener);
      // The latest listener's extensions are the ones the plugin takes.
      void accept(options.extensions ?? []);
      return () => {
        if (!listeners.delete(listener) || listeners.size > 0) return;
        document.removeEventListener("dragover", onDragOver, true);
        document.removeEventListener("drop", onDrop, true);
        void accept(null);
      };
    },
  };

  return {
    api,
    receive(push) {
      paths = { paths: [...push.paths], at: performance.now() };
      deliver();
    },
    dispose() {
      if (listeners.size === 0) return;
      listeners.clear();
      document.removeEventListener("dragover", onDragOver, true);
      document.removeEventListener("drop", onDrop, true);
    },
  };
}
