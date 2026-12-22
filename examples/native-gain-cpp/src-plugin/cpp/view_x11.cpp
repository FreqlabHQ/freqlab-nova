// The editor on Linux: a child window of the host's X11 window, drawn with plain Xlib (its
// text in the server's core fonts, Latin-1). X11 works in physical pixels and the panel in
// logical ones, so coordinates are divided by the scale the host reports.
//
// The window has its own connection to the X server. Its events are read when the editor
// idles (every 33 ms, on the host's GUI thread), which is also when it redraws: no thread
// or event loop of its own.
#include <X11/Xlib.h>

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <memory>
#include <string>
#include <utility>
#include <vector>

#include "view.h"

namespace nova_gain_cpp {
namespace {

// Two presses closer than this are a double click.
constexpr Time kDoubleClickMs = 400;

unsigned int physical(double logical, double scale) {
    return static_cast<unsigned int>(std::max(std::round(logical * scale), 1.0));
}

// A 24-bit TrueColor pixel, the default visual of the X servers DAWs run on.
unsigned long pixel(Color color) {
    auto channel = [](double value) {
        return static_cast<unsigned long>(std::round(std::clamp(value, 0.0, 1.0) * 255.0));
    };
    return channel(color.red) << 16 | channel(color.green) << 8 | channel(color.blue);
}

// `text` (UTF-8) in Latin-1, the core fonts' encoding: other characters become `?`.
std::string latin1(const std::string &text) {
    std::string result;
    for (size_t index = 0; index < text.size();) {
        const auto lead = static_cast<unsigned char>(text[index]);
        const size_t length = lead < 0x80 ? 1 : lead >> 5 == 0x6 ? 2 : lead >> 4 == 0xe ? 3 : 4;
        uint32_t code = length == 1 ? lead : lead & (0xff >> (length + 1));
        for (size_t next = 1; next < length && index + next < text.size(); ++next) {
            code = code << 6 | (static_cast<unsigned char>(text[index + next]) & 0x3f);
        }
        result.push_back(code <= 0xff ? static_cast<char>(code) : '?');
        index += length;
    }
    return result;
}

// `text` broken at spaces into lines no wider than `limit` in `font`; a word wider than
// the limit gets a line of its own.
std::vector<std::string> wrap(const std::string &text, int limit, XFontStruct *font) {
    std::vector<std::string> lines;
    std::string line;
    size_t start = 0;
    while (start <= text.size()) {
        size_t end = text.find(' ', start);
        if (end == std::string::npos) {
            end = text.size();
        }
        const std::string word = text.substr(start, end - start);
        const std::string longer = line.empty() ? word : line + ' ' + word;
        if (!line.empty() && XTextWidth(font, longer.data(), static_cast<int>(longer.size())) > limit) {
            lines.push_back(line);
            line = word;
        } else {
            line = longer;
        }
        start = end + 1;
    }
    if (!line.empty()) {
        lines.push_back(line);
    }
    return lines;
}

class X11View final : public View {
public:
    X11View(Display *display, ::Window window, double scale, unsigned int width, unsigned int height,
            std::unique_ptr<Panel> panel)
        : display_(display), window_(window), gc_(XCreateGC(display, window, 0, nullptr)),
          panel_(std::move(panel)), scale_(scale), width_(width), height_(height) {}

    ~X11View() override {
        // The panel ends a gesture with the host before the window goes.
        panel_.reset();
        for (const auto &[pixels, font] : fonts_) {
            if (font) {
                XFreeFont(display_, font);
            }
        }
        XFreeGC(display_, gc_);
        XDestroyWindow(display_, window_);
        XCloseDisplay(display_);
    }

    void resized(nova_size size, double scale) override {
        scale_ = scale;
        width_ = physical(size.width, scale);
        height_ = physical(size.height, scale);
        XResizeWindow(display_, window_, width_, height_);
        paint();
    }

    void idle() override {
        const bool events = read_events();
        if (panel_->idle() || events) {
            paint();
        }
    }

private:
    void paint() {
        const Scene scene = panel_->paint(width_ / scale_, height_ / scale_);
        for (const Fill &fill : scene.fills) {
            const XRectangle area = physical_rect(fill.rect);
            XSetForeground(display_, gc_, pixel(fill.color));
            XFillRectangle(display_, window_, gc_, area.x, area.y, area.width, area.height);
        }
        for (const Label &label : scene.labels) {
            draw_label(label);
        }
        XFlush(display_);
    }

    XRectangle physical_rect(Rect rect) const {
        return XRectangle{static_cast<short>(std::round(rect.x * scale_)),
                          static_cast<short>(std::round(rect.y * scale_)),
                          static_cast<unsigned short>(physical(rect.width, scale_)),
                          static_cast<unsigned short>(physical(rect.height, scale_))};
    }

    // A core font of about `size` logical pixels: Helvetica where the server has it, else
    // `fixed`, which every X server has. Null when neither loads.
    XFontStruct *load_font(double size) {
        const unsigned int pixels = physical(size, scale_);
        for (const auto &[loaded, font] : fonts_) {
            if (loaded == pixels) {
                return font;
            }
        }
        const std::string helvetica =
            "-*-helvetica-medium-r-normal--" + std::to_string(pixels) + "-*-*-*-p-*-iso8859-1";
        XFontStruct *font = XLoadQueryFont(display_, helvetica.c_str());
        if (!font) {
            font = XLoadQueryFont(display_, "fixed");
        }
        fonts_.emplace_back(pixels, font);
        return font;
    }

    // Draws `label` wrapped at spaces to its rectangle's width (whole lines only), or
    // centred on one line, clipped to the rectangle.
    void draw_label(const Label &label) {
        XFontStruct *loaded = load_font(label.size);
        if (!loaded) {
            return;
        }
        XRectangle area = physical_rect(label.rect);
        const std::string text = latin1(label.text);
        const int line_height = std::max(loaded->ascent + loaded->descent, 1);
        std::vector<std::pair<int, std::string>> lines;
        int top = area.y;
        if (label.centered) {
            const int width = XTextWidth(loaded, text.data(), static_cast<int>(text.size()));
            lines.emplace_back(area.x + (area.width - width) / 2, text);
            top += (area.height - line_height) / 2;
        } else {
            for (std::string &line : wrap(text, area.width, loaded)) {
                if (static_cast<int>(lines.size() + 1) * line_height > area.height) {
                    break;
                }
                lines.emplace_back(area.x, std::move(line));
            }
        }
        XSetForeground(display_, gc_, pixel(label.color));
        XSetFont(display_, gc_, loaded->fid);
        XSetClipRectangles(display_, gc_, 0, 0, &area, 1, Unsorted);
        for (size_t index = 0; index < lines.size(); ++index) {
            const auto &[x, line] = lines[index];
            XDrawString(display_, window_, gc_, x, top + loaded->ascent + static_cast<int>(index) * line_height,
                        line.data(), static_cast<int>(line.size()));
        }
        XSetClipMask(display_, gc_, None);
    }

    // Handles the window's pending events; true when it needs redrawing.
    bool read_events() {
        bool redraw = false;
        while (XPending(display_) > 0) {
            XEvent event;
            XNextEvent(display_, &event);
            switch (event.type) {
            case Expose:
                redraw = true;
                break;
            case ButtonPress:
                if (event.xbutton.button == Button1) {
                    const Time time = event.xbutton.time;
                    const double x = event.xbutton.x / scale_;
                    const double y = event.xbutton.y / scale_;
                    if (has_last_press_ && time - last_press_ < kDoubleClickMs) {
                        has_last_press_ = false;
                        panel_->double_click(x, y);
                        redraw = true;
                    } else {
                        has_last_press_ = true;
                        last_press_ = time;
                        panel_->press(x, y);
                    }
                }
                break;
            case MotionNotify:
                redraw |= panel_->drag_to(event.xmotion.y / scale_, height_ / scale_);
                break;
            case ButtonRelease:
                if (event.xbutton.button == Button1) {
                    panel_->release();
                } else if (event.xbutton.button == Button3) {
                    panel_->context_menu(event.xbutton.x / scale_, event.xbutton.y / scale_);
                }
                break;
            default:
                break;
            }
        }
        return redraw;
    }

    Display *display_;
    ::Window window_;
    GC gc_;
    std::unique_ptr<Panel> panel_;
    double scale_;
    unsigned int width_;
    unsigned int height_;
    bool has_last_press_ = false;
    Time last_press_ = 0;
    // The fonts loaded so far, by pixel size (null where none could be).
    std::vector<std::pair<unsigned int, XFontStruct *>> fonts_;
};

} // namespace

std::unique_ptr<View> open_view(const nova_parent_window &parent, nova_size size, double scale,
                                std::unique_ptr<Panel> panel) {
    const nova_editor_host *host = panel->host();
    if (parent.api != NOVA_WINDOW_X11 || parent.x11_window == 0) {
        host->log(host, NOVA_LOG_ERROR, "the host's parent isn't an X11 window");
        return nullptr;
    }
    Display *display = XOpenDisplay(nullptr);
    if (!display) {
        host->log(host, NOVA_LOG_ERROR, "no X11 display");
        return nullptr;
    }
    const unsigned int width = physical(size.width, scale);
    const unsigned int height = physical(size.height, scale);
    const ::Window window = XCreateSimpleWindow(display, static_cast<::Window>(parent.x11_window), 0, 0, width,
                                                height, 0, 0, 0);
    XSelectInput(display, window, ExposureMask | ButtonPressMask | ButtonReleaseMask | Button1MotionMask);
    XMapRaised(display, window);
    XFlush(display);
    return std::make_unique<X11View>(display, window, scale, width, height, std::move(panel));
}

} // namespace nova_gain_cpp
