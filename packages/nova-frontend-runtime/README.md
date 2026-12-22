# @freqlab/nova-frontend-runtime

How a Nova editor page talks to the host. Plugin pages and the other Nova packages go
through it rather than through `@novonotes/webview-bridge` directly.

- typed commands (`runtime.invoke<TResponse>()`) and push channels
  (`runtime.createChannel<T>()`)
- the runtime context (`get_frontend_runtime_context`)
- console output forwarded to the plugin's log (`write_to_log`)
- host key routing: keys such as Space stay with the host, and focus goes back to it
  after GUI operations (`focus_host_window`)
- native cursors (`apply_native_cursor`) in hosts where the page's CSS cursors don't
  show (`nativeCursorBridge` in the runtime context)
- host GUI resizing (`begin_gui_resize_drag`, `request_gui_resize`,
  `end_gui_resize_drag`)

Parameters, presets and other plugin commands belong to the plugin, not this package.
Tests pass a `FrontendTransport` to `createFrontendRuntime()` instead of needing a
WebView host.

## Example

```ts
import {
  createFrontendRuntime,
  installConsoleLogPipe,
  installHostKeyRouting,
  installNativeCursorBridge,
  installResizeBridge,
} from "@freqlab/nova-frontend-runtime";

const runtime = createFrontendRuntime();
const events = runtime.createChannel<{ type: string }>((event) => {
  console.info(event.type);
});
await runtime.invoke("subscribe", { channel: events });
installConsoleLogPipe(runtime.writeToLog);

const { restoreHostFocus } = installHostKeyRouting(runtime);

installResizeBridge({
  runtime,
  resizeGrip,
  restoreHostFocus,
});

installNativeCursorBridge({
  runtime,
  onError: (error) => console.warn(error),
});
```
