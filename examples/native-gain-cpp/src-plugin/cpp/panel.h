// The editor's state and logic, independent of the platform's view: what to draw, and
// what the pointer does to the gain.
#pragma once

#include <atomic>
#include <cstdint>
#include <memory>
#include <optional>
#include <string>
#include <thread>
#include <vector>

#include "nova_editor.h"

namespace nova_gain_cpp {

// An sRGB colour, 0..1 per channel.
struct Color {
    double red, green, blue;
};

// A rectangle in logical pixels, from the editor's top left.
struct Rect {
    double x, y, width, height;
};

struct Fill {
    Rect rect;
    Color color;
};

// Text in `rect`: wrapped at spaces from its top left (lines past its bottom are left
// out), or, `centered`, on one line in its middle. `size` is the font's, in logical pixels.
struct Label {
    std::string text;
    Rect rect;
    double size;
    Color color;
    bool centered;
};

// What the view draws: the rectangles back to front, then the labels over them.
struct Scene {
    std::vector<Fill> fills;
    std::vector<Label> labels;
};

// The banner's sentence while the processor is stopped.
extern const char *const kStopped;

// The glide back to the default gain, on a thread of its own: the edits come from there
// through a `nova_editor_handle`, as they would from a toolkit that runs the editor on its
// own thread, and step every 4 ms rather than with the view's 30 Hz idle.
class Glide {
public:
    // Takes over `handle`'s reference.
    Glide(const nova_editor_handle *handle, uint32_t gain, double home);
    // Stops the glide where it is (its gesture ends), waits for its thread and releases
    // the handle.
    ~Glide();
    Glide(const Glide &) = delete;
    Glide &operator=(const Glide &) = delete;

private:
    const nova_editor_handle *handle_;
    std::atomic<bool> stop_{false};
    std::thread thread_;
};

class Panel {
public:
    explicit Panel(const nova_editor_host *host);
    // A view closed mid-drag or mid-glide still ends its gesture.
    ~Panel();
    Panel(const Panel &) = delete;
    Panel &operator=(const Panel &) = delete;

    const nova_editor_host *host() const { return host_; }

    // Catches up with the plugin; true when the view needs redrawing.
    bool idle();
    // What to draw in a view `width` by `height`.
    Scene paint(double width, double height);
    // The left button went down at `(x, y)`: Reload on the banner's button asks the host
    // to restart the plugin, the rest of the banner takes no clicks, and anywhere else a
    // gesture starts.
    void press(double x, double y);
    // The pointer moved to `y` while pressed, in a view `height` tall; true when the
    // view needs redrawing.
    bool drag_to(double y, double height);
    // The left button went up: the gesture ends.
    void release();
    // A double-click at `(x, y)`: off the banner, the gain glides back to its default, as
    // one gesture.
    void double_click(double x, double y);
    // A right-click at `(x, y)`: the host's menu for the gain.
    void context_menu(double x, double y);

private:
    // Where the banner was last drawn, for the pointer.
    struct Banner {
        Rect area;
        Rect reload;
    };

    // Reads the fault from the host: whether the processor stopped, and the panic's text.
    void read_fault();
    // Adds the banner across the top of a view `width` wide to `scene`.
    Banner add_banner(double width, Scene &scene) const;
    bool on_banner(double x, double y) const;

    const nova_editor_host *host_;
    uint32_t gain_;      // the gain's parameter index
    double gain_default_; // its plain default
    uint32_t level_tag_; // the DSP's "level" message
    double position_ = 0; // the gain as a 0..1 control position
    double level_ = 0;    // the meter, 0..1
    bool dragging_ = false;
    double drag_y_ = 0;
    double drag_position_ = 0;
    std::unique_ptr<Glide> glide_;
    // The host has the fault calls (nova_editor.h 1.x hosts before them don't).
    bool has_fault_ = false;
    bool faulted_ = false;
    std::string fault_message_; // debug builds only
    std::optional<Banner> banner_;
};

} // namespace nova_gain_cpp
