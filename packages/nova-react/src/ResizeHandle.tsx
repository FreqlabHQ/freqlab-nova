import { installResizeBridge } from "@freqlab/nova-frontend-runtime";
import { useEffect, useRef, type HTMLAttributes } from "react";
import { useStore } from "zustand";

import { useNova } from "./context";
import { withClass } from "./class-name";

/**
 * A corner grip that asks the host to resize the editor, for hosts whose plugin windows
 * have no resizable frame. Sizes stay within plugin.toml's `min_size`, `max_size` and
 * `keep_aspect_ratio`. The drag follows the pointer on the screen, not in the page, so it
 * stays steady while the page resizes under it.
 *
 * Render it anywhere: the theme pins `.nova-resize-handle` to the bottom-right corner. It
 * renders nothing when plugin.toml sets `resizable = false`.
 */
export function ResizeHandle({ className, ...rest }: HTMLAttributes<HTMLDivElement>) {
  const client = useNova();
  const grip = useRef<HTMLDivElement>(null);
  const resizable = useStore(client.store, (s) => s.plugin?.ui?.resizable ?? true);
  useEffect(() => {
    if (!resizable || !grip.current) return;
    const bridge = installResizeBridge({ runtime: client.runtime, resizeGrip: grip.current });
    return () => bridge.dispose();
  }, [client, resizable]);
  if (!resizable) return null;
  return (
    <div
      ref={grip}
      className={withClass("nova-resize-handle", className)}
      aria-hidden="true"
      title="Resize"
      {...rest}
    />
  );
}
