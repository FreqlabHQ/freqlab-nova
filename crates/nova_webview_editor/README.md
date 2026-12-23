# nova_webview_editor

The wxp WebView session that loads the editor page (the embedded bundle, or the Vite dev
server in debug builds), supervises it and shows a native notice when it can't, plus the
frontend runtime's resize and cursor commands.

It runs inside the editor host, `nova_gui_host`, which owns the format-facing GUI extension,
the GUI thread lease, sizes and host quirks. A plugin without a web editor doesn't link this
crate (nova_plugin's `editor` feature).

## Assumptions

- `set_parent()` fixes the UI thread, and the editor is created on that thread
- A single host UI thread per process is assumed; hosts that use several fail
- Floating windows on Linux only (the editor helper's own X11 or Wayland window); elsewhere
  the editor embeds

## Reference

For wxp crate usage, see the [wxp README](../../vendor/wxp/README.md).
