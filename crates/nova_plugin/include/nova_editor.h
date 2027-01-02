/*
 * Freqlab Nova: the C ABI for native editors.
 *
 * A plugin's editor written in C, C++ or any language with C linkage. The editor fills in
 * a `nova_editor` and returns it from a function the plugin's Rust code calls in
 * `Dsp::editor` (through `nova_plugin::CEditor`). Nova calls `create` each time the host
 * shows the editor; the editor makes a child view of the host's window and returns a
 * `nova_editor_window`. Through the `nova_editor_host` it is given, the editor reads and
 * edits parameters, exchanges messages with the DSP and asks the host for a new size.
 *
 * Versions
 *   `NOVA_EDITOR_ABI_VERSION` changes only when a change breaks existing editors; Nova
 *   refuses an editor built for another version. Within a version, structs only grow at
 *   the end, and each carries its size in `struct_size`:
 *   - Set `struct_size` to `sizeof` of the structs you fill in (`nova_editor`,
 *     `nova_editor_window`, `nova_param_info`); Nova reads only what fits.
 *   - A `nova_editor_host` function appended within a version may be missing from an
 *     older Nova: before calling one the header marks as appended, check
 *     `NOVA_EDITOR_HOST_HAS(host, function)`.
 *
 * Threads
 *   Every call, both ways, happens on the host's GUI (main) thread, which all plugins in
 *   the process share, except a `nova_editor_handle`'s, which may come from any thread.
 *   Never call the host's functions from another thread, and never block the GUI thread
 *   waiting for the audio thread.
 *
 * Ownership and lifetime
 *   - `nova_editor` is the editor's, and must stay valid while the plugin is loaded (a
 *     static is usual).
 *   - `create` receives `parent` for the call only: copy what you need. `host` is valid
 *     from `create` until `destroy` returns; don't keep it longer.
 *   - The `nova_editor_window` that `create` returns is the editor's. Nova calls
 *     `destroy` exactly once, and never touches the window afterwards. `destroy` removes
 *     the view from its parent and releases every OS and GPU resource there and then
 *     (hosts open and close editors often), then frees the window.
 *   - Strings Nova returns (`nova_param_info`'s) are valid until `destroy` returns.
 *     Strings Nova copies into your buffers are NUL-terminated UTF-8.
 *   - Strings the editor passes in are NUL-terminated UTF-8, read during the call only.
 *
 * Errors
 *   No C++ exception may leave a callback: catch everything at the boundary (or mark the
 *   callbacks `noexcept`). Nova never unwinds into the editor either. `create` returns
 *   NULL when it can't open; log why with `host->log` first.
 *
 * Re-entrancy
 *   `resized` may arrive from inside `host->request_resize`. Don't call `request_resize`
 *   from `resized`.
 *
 * Sizes are logical pixels: points on macOS, DIPs on Windows, physical pixels divided by
 * the scale on X11. `scale` is physical pixels per logical pixel as the host reports it;
 * on macOS it is always 1 because AppKit scales views itself.
 */
#ifndef NOVA_EDITOR_H
#define NOVA_EDITOR_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define NOVA_EDITOR_ABI_VERSION 1u

/* Whether `host` has `function` (one appended within the version). */
#define NOVA_EDITOR_HOST_HAS(host, function)                                                  \
    ((host)->struct_size >= offsetof(nova_editor_host, function) + sizeof((host)->function) && \
     (host)->function != NULL)

typedef struct nova_size {
    double width;
    double height;
} nova_size;

/* `nova_parent_window.api`. */
enum {
    NOVA_WINDOW_COCOA = 1, /* `view` is an NSView * */
    NOVA_WINDOW_WIN32 = 2, /* `view` is an HWND */
    NOVA_WINDOW_X11 = 3,   /* `x11_window` is the X11 Window; `view` is NULL */
    NOVA_WINDOW_UIKIT = 4, /* `view` is a UIView * (iOS AUv3) */
};

/* The host's window, which the editor's view becomes a child of. */
typedef struct nova_parent_window {
    uint32_t api;
    void *view;
    uint64_t x11_window;
} nova_parent_window;

/* `nova_param_info.kind`. */
enum {
    NOVA_PARAM_FLOAT = 0,
    NOVA_PARAM_INT = 1,
    NOVA_PARAM_BOOL = 2,
    NOVA_PARAM_CHOICE = 3,
};

/* `nova_param_info.flags`. */
enum {
    NOVA_PARAM_READONLY = 1u << 0,    /* an output the DSP writes; edits are ignored */
    NOVA_PARAM_AUTOMATABLE = 1u << 1,
    NOVA_PARAM_HIDDEN = 1u << 2,
    NOVA_PARAM_BYPASS = 1u << 3,
    NOVA_PARAM_INVERTED = 1u << 4,    /* controls show the range reversed */
};

/* A parameter, as plugin.toml declares it. Values are plain (the parameter's units). */
typedef struct nova_param_info {
    uint32_t struct_size; /* set by the editor to sizeof(nova_param_info) */
    uint32_t id;          /* the stable ID hosts save */
    const char *key;      /* plugin.toml's key */
    const char *name;
    const char *unit;
    const char *group;
    uint32_t kind;
    uint32_t flags;
    double min;
    double max;
    double default_value;
    uint32_t step_count;  /* steps between min and max; 0 when continuous */
    uint32_t precision;   /* decimals shown */
} nova_param_info;

/* A small message between the editor and the DSP: a tag (`nova_message_tag` of its
 * name) and up to eight numbers, zero past the ones sent. */
typedef struct nova_message {
    uint32_t tag;
    float values[8];
} nova_message;

/* The tag for a message name: 32-bit FNV-1a, as `nova_plugin::message_tag` computes. */
static inline uint32_t nova_message_tag(const char *name) {
    uint32_t hash = 0x811c9dc5u;
    for (; *name != '\0'; ++name) {
        hash ^= (uint8_t)*name;
        hash *= 0x01000193u;
    }
    return hash;
}

/* `nova_editor_host.plugin_format`. */
enum {
    NOVA_FORMAT_CLAP = 0,
    NOVA_FORMAT_VST3 = 1,
    NOVA_FORMAT_AU = 2,
    NOVA_FORMAT_AAX = 3,
    NOVA_FORMAT_STANDALONE = 4,
    /* The web build and offline renders have no native editor. */
    NOVA_FORMAT_WEB = 5,
    NOVA_FORMAT_OFFLINE = 6,
    NOVA_FORMAT_LV2 = 7,
};

/* `nova_editor_host.log` levels. */
enum {
    NOVA_LOG_ERROR = 1,
    NOVA_LOG_WARN = 2,
    NOVA_LOG_INFO = 3,
    NOVA_LOG_DEBUG = 4,
};

typedef struct nova_editor_handle nova_editor_handle;

/*
 * What Nova gives an open editor. Every function takes the struct itself as `host`.
 * Parameters are named by index, in plugin.toml's order; an index past `param_count`
 * reads as 0 (or false) and changes nothing.
 */
typedef struct nova_editor_host nova_editor_host;
struct nova_editor_host {
    uint32_t struct_size; /* sizeof(nova_editor_host) as Nova was built */
    uint32_t abi_version; /* NOVA_EDITOR_ABI_VERSION as Nova was built */
    void *host_data;      /* Nova's; don't touch */

    uint32_t (*param_count)(const nova_editor_host *host);
    /* Fills `info` (its `struct_size` set by the caller); false for a bad index, a null
     * `info` or a `struct_size` smaller than the nova_param_info Nova was built with. */
    bool (*param_info)(const nova_editor_host *host, uint32_t index, nova_param_info *info);
    double (*param_value)(const nova_editor_host *host, uint32_t index);
    /* The value as a 0..1 control position (its taper applied). */
    double (*param_normalized)(const nova_editor_host *host, uint32_t index);
    /* `plain` as the parameter's text, with its unit, into `buffer` (`capacity` bytes,
     * truncated and NUL-terminated). Returns the full text's length in bytes, without the
     * NUL, as snprintf does. */
    size_t (*format_param)(const nova_editor_host *host, uint32_t index, double plain, char *buffer,
                           size_t capacity);
    /* Typed text as a plain value (clamped and snapped) into `plain`; false when it
     * doesn't read. */
    bool (*parse_param)(const nova_editor_host *host, uint32_t index, const char *text, double *plain);

    /* A gesture (a drag): `begin_edit`, any number of `set_param`, `end_edit`. The host
     * records one automation pass and one undo step. The setters return the value
     * applied (clamped and snapped). */
    void (*begin_edit)(const nova_editor_host *host, uint32_t index);
    double (*set_param)(const nova_editor_host *host, uint32_t index, double plain);
    double (*set_param_normalized)(const nova_editor_host *host, uint32_t index, double normalized);
    void (*end_edit)(const nova_editor_host *host, uint32_t index);
    /* The parameter's default, as one gesture; returns the value applied. */
    double (*reset_param)(const nova_editor_host *host, uint32_t index);
    /* Calls `changed` for each parameter changed other than by this editor (automation, a
     * preset, a state load) since the last call, with its plain value. */
    void (*drain_param_changes)(const nova_editor_host *host, void *context,
                                void (*changed)(void *context, uint32_t index, double plain));

    /* To `Dsp::message`; false when the queue is full. */
    bool (*send_to_dsp)(const nova_editor_host *host, const nova_message *message);
    /* Calls `received` for each message for the editor, in order. */
    void (*drain_messages)(const nova_editor_host *host, void *context,
                           void (*received)(void *context, const nova_message *message));

    /* The plugin data, a JSON object saved with the session, into `buffer` as
     * `format_param` does. */
    size_t (*data)(const nova_editor_host *host, char *buffer, size_t capacity);
    /* Replaces the plugin data; false unless `json` is a JSON object. */
    bool (*set_data)(const nova_editor_host *host, const char *json);
    /* Whether the plugin data changed other than through this editor since the last call. */
    bool (*data_changed)(const nova_editor_host *host);
    /* The editor's own state (a JSON object saved with the session), as `data`. */
    size_t (*editor_state)(const nova_editor_host *host, char *buffer, size_t capacity);
    /* Saved without marking the session changed: keep what the user would mind losing in
     * the plugin data (`set_data`). */
    bool (*set_editor_state)(const nova_editor_host *host, const char *json);

    /* Asks the host for `size` (kept within plugin.toml's limits). True when the host
     * agreed, with the size the editor has now in `result` (may be NULL); `resized`
     * follows when it changed. */
    bool (*request_resize)(const nova_editor_host *host, nova_size size, nova_size *result);
    /* The host's menu for a parameter (automation, MIDI learn) at `(x, y)` from the
     * editor's top left; false when the host has none. */
    bool (*show_param_menu)(const nova_editor_host *host, uint32_t index, double x, double y);
    /* `NOVA_FORMAT_*`: the format the host loaded the plugin as. */
    uint32_t (*plugin_format)(const nova_editor_host *host);
    /* A line in the plugin's log. */
    void (*log)(const nova_editor_host *host, uint32_t level, const char *message);

    /* A new handle on this editor's parameter and message calls for other threads,
     * holding one reference (see `nova_editor_handle`); NULL when none could be made. */
    const nova_editor_handle *(*new_handle)(const nova_editor_host *host);

    /* Appended within version 1: check `NOVA_EDITOR_HOST_HAS(host, request_reload)` first
     * (the four arrived together).
     *
     * When the DSP panics, Nova outputs silence until the host restarts the plugin. Show a
     * banner ("Stopped processing after an internal error; audio muted") with a Reload
     * button that calls `request_reload`; the new processor clears the fault. A host may
     * not honour the request: if the fault stays, tell the user to reopen the session or
     * add the plugin again. */
    /* Whether the processor stopped after an internal error. */
    bool (*processor_faulted)(const nova_editor_host *host);
    /* The panic's text into `buffer` as `format_param` does: debug builds only, while
     * faulted; empty otherwise (the plugin's log has it). */
    size_t (*fault_message)(const nova_editor_host *host, char *buffer, size_t capacity);
    /* Whether `processor_faulted` changed since the last call. */
    bool (*fault_changed)(const nova_editor_host *host);
    /* While faulted, asks the host to restart the plugin; false, asking nothing, otherwise. */
    bool (*request_reload)(const nova_editor_host *host);

    /* Appended within version 1: check `NOVA_EDITOR_HOST_HAS(host, perform_param_menu)`
     * first (the two arrived together).
     *
     * Nova's own menu for a parameter, for when `show_param_menu` returns false (AU and
     * LV2 hosts, the standalone): the same items in the same order as the web editor's.
     * JSON into `buffer` as `format_param` does: an array of
     * `{"type":"entry","label","action","enabled","checked"}`, `{"type":"separator"}` and
     * `{"type":"submenu","label","items"}`. An entry's `action` is "enterValue" (ask for
     * text, then `parse_param` and `set_param` in one gesture), "reset" (`reset_param`) or
     * a number for `perform_param_menu`. */
    size_t (*param_menu)(const nova_editor_host *host, uint32_t index, char *buffer,
                         size_t capacity);
    /* Performs a numeric `action` of `param_menu` (MIDI learn, the plugin's own items);
     * false for one the menu doesn't have. */
    bool (*perform_param_menu)(const nova_editor_host *host, uint32_t index, uint32_t action);

    /* Appended within version 1: check `NOVA_EDITOR_HOST_HAS(host, request_bus_config)`
     * first (the two arrived together).
     *
     * plugin.toml's `[audio] bus_configs`: the set in use and every set's name, as JSON
     * into `buffer` as `format_param` does: `{"index":0,"names":["Stereo","Side-chain"]}`
     * (no names without bus sets). */
    size_t (*bus_config)(const nova_editor_host *host, char *buffer, size_t capacity);
    /* Asks for bus set `index`: the plugin changes its own buses (while inactive; the host
     * restarts it first), and `bus_config` follows once it's applied. False out of range. */
    bool (*request_bus_config)(const nova_editor_host *host, uint32_t index);
};

/*
 * The parameter and message calls of `nova_editor_host`, for any thread: for an editor
 * that edits from a thread of its own (an animation, a toolkit's render thread). Edits
 * reach the host as the GUI thread's do. Changes and messages have one reader, shared
 * with the host and every handle: drain them in one place.
 *
 * Every function, `retain` and `release` included, may be called from any thread, and
 * takes the handle itself as `handle`. Parameters are named by index as on the host.
 *
 * Ownership and lifetime
 *   - `new_handle` returns a handle holding one reference. `retain` adds one; `release`
 *     gives one up, and the last frees the handle. Never use a handle after releasing
 *     the reference you held.
 *   - The handle outlives the editor safely: it doesn't keep the plugin alive or the
 *     editor open. After the editor closes, `request_param_menu` does nothing; once the
 *     plugin is destroyed, reads give 0 (or false) and edits and messages go nowhere.
 *   - Its functions are the plugin library's code: release every reference, and stop the
 *     threads that use it, before `destroy` returns.
 */
struct nova_editor_handle {
    uint32_t struct_size; /* sizeof(nova_editor_handle) as Nova was built */

    void (*retain)(const nova_editor_handle *handle);
    void (*release)(const nova_editor_handle *handle);

    /* As the host's functions of the same name. */
    uint32_t (*param_count)(const nova_editor_handle *handle);
    double (*param_value)(const nova_editor_handle *handle, uint32_t index);
    double (*param_normalized)(const nova_editor_handle *handle, uint32_t index);
    size_t (*format_param)(const nova_editor_handle *handle, uint32_t index, double plain,
                           char *buffer, size_t capacity);
    bool (*parse_param)(const nova_editor_handle *handle, uint32_t index, const char *text,
                        double *plain);
    void (*begin_edit)(const nova_editor_handle *handle, uint32_t index);
    double (*set_param)(const nova_editor_handle *handle, uint32_t index, double plain);
    double (*set_param_normalized)(const nova_editor_handle *handle, uint32_t index,
                                   double normalized);
    void (*end_edit)(const nova_editor_handle *handle, uint32_t index);
    double (*reset_param)(const nova_editor_handle *handle, uint32_t index);
    void (*drain_param_changes)(const nova_editor_handle *handle, void *context,
                                void (*changed)(void *context, uint32_t index, double plain));
    bool (*send_to_dsp)(const nova_editor_handle *handle, const nova_message *message);
    void (*drain_messages)(const nova_editor_handle *handle, void *context,
                           void (*received)(void *context, const nova_message *message));

    /* Asks for the host's menu for a parameter at `(x, y)` from the editor's top left. The
     * host shows it only on its GUI thread, so the request waits for the editor's next
     * idle tick (within 33 ms). A later request replaces one still waiting; one made while
     * the editor is hidden, or after it closed, is dropped. */
    void (*request_param_menu)(const nova_editor_handle *handle, uint32_t index, double x,
                               double y);
    /* `NOVA_FORMAT_*`: the format the host loaded the plugin as. */
    uint32_t (*plugin_format)(const nova_editor_handle *handle);
};

/* An open editor, made by `nova_editor.create`. Callbacks the editor doesn't need may be
 * NULL, except `destroy`. */
typedef struct nova_editor_window nova_editor_window;
struct nova_editor_window {
    uint32_t struct_size; /* sizeof(nova_editor_window) */
    void *window_data;    /* the editor's */
    /* The host resized the editor or changed its scale. */
    void (*resized)(const nova_editor_window *window, nova_size size, double scale);
    /* About 30 times a second while visible: catch up with `drain_param_changes` and
     * `drain_messages` here. */
    void (*idle)(const nova_editor_window *window);
    /* The host showed the editor again after hiding it. */
    void (*shown)(const nova_editor_window *window);
    /* The host hid the editor without closing it. */
    void (*hidden)(const nova_editor_window *window);
    /* Closes the editor and frees the window (see the lifetime rules above). */
    void (*destroy)(const nova_editor_window *window);
};

/* The editor: one per plugin library, valid while it is loaded. */
typedef struct nova_editor nova_editor;
struct nova_editor {
    uint32_t struct_size; /* sizeof(nova_editor) */
    uint32_t abi_version; /* NOVA_EDITOR_ABI_VERSION */
    void *editor_data;    /* the editor's */
    /* Opens the editor as a child view of `parent`, `size` big at `scale`. Called each
     * time the host shows the editor, and again when it moves the editor to another
     * parent. NULL when it can't open. */
    const nova_editor_window *(*create)(const nova_editor *editor, const nova_parent_window *parent,
                                        nova_size size, double scale, const nova_editor_host *host);
};

#ifdef __cplusplus
}
#endif

#endif /* NOVA_EDITOR_H */
