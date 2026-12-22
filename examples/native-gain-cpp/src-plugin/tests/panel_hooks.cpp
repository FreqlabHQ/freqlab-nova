// The C++ panel as C functions, for tests/panel.rs to drive over Nova's test host.
#include "../cpp/panel.h"

using nova_gain_cpp::Label;
using nova_gain_cpp::Panel;
using nova_gain_cpp::Scene;

extern "C" {

Panel *nova_gain_cpp_test_panel_new(const nova_editor_host *host) { return new Panel(host); }

void nova_gain_cpp_test_panel_free(Panel *panel) { delete panel; }

bool nova_gain_cpp_test_panel_idle(Panel *panel) { return panel->idle(); }

// Paints the panel `width` by `height`: how many labels it drew, and into `rect` (x, y,
// width, height) the rectangle of the one reading `text`, if any.
size_t nova_gain_cpp_test_panel_paint(Panel *panel, double width, double height, const char *text,
                                      double rect[4], bool *found) {
    const Scene scene = panel->paint(width, height);
    *found = false;
    for (const Label &label : scene.labels) {
        if (label.text == text) {
            *found = true;
            rect[0] = label.rect.x;
            rect[1] = label.rect.y;
            rect[2] = label.rect.width;
            rect[3] = label.rect.height;
        }
    }
    return scene.labels.size();
}

const char *nova_gain_cpp_test_stopped() { return nova_gain_cpp::kStopped; }

void nova_gain_cpp_test_panel_press(Panel *panel, double x, double y) { panel->press(x, y); }

bool nova_gain_cpp_test_panel_drag_to(Panel *panel, double y, double height) {
    return panel->drag_to(y, height);
}

void nova_gain_cpp_test_panel_release(Panel *panel) { panel->release(); }

} // extern "C"
