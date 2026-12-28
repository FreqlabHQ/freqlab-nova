# nova_webview_editor

Loads the editor page (the embedded bundle, or the Vite dev server in debug builds) into a
wxp WebView, watches it, and shows a native notice if it can't load. It also handles the
frontend runtime's resize and cursor commands.

It runs inside the editor host, `nova_gui_host`, which owns the format-facing GUI extension,
the GUI thread lease, sizes and host quirks. A plugin without a web editor doesn't link this
crate (nova_plugin's `editor` feature).

## Assumptions

- `set_parent()` fixes the UI thread, and the editor is created on that thread.
- There is one host UI thread per process; hosts that use several fail.
- The editor floats in its own window on Linux (the helper's X11 or Wayland window) and is
  embedded elsewhere.

## Reference

For wxp crate usage, see the [wxp README](../../vendor/wxp/README.md).
