// The `nova_editor` the Rust side hands to Nova, and the window callbacks, which forward
// to the platform's view. No exception leaves these functions.
#include <exception>
#include <memory>
#include <new>

#include "nova_editor.h"
#include "panel.h"
#include "view.h"

namespace nova_gain_cpp {
namespace {

struct Window {
    nova_editor_window table;
    std::unique_ptr<View> view;
};

Window *window_of(const nova_editor_window *table) {
    return static_cast<Window *>(table->window_data);
}

void resized(const nova_editor_window *table, nova_size size, double scale) noexcept {
    window_of(table)->view->resized(size, scale);
}

void idle(const nova_editor_window *table) noexcept { window_of(table)->view->idle(); }

void destroy(const nova_editor_window *table) noexcept { delete window_of(table); }

const nova_editor_window *create(const nova_editor *, const nova_parent_window *parent, nova_size size,
                                 double scale, const nova_editor_host *host) noexcept {
    try {
        auto view = open_view(*parent, size, scale, std::make_unique<Panel>(host));
        if (!view) {
            return nullptr;
        }
        auto *window = new Window{};
        window->table.struct_size = sizeof(nova_editor_window);
        window->table.window_data = window;
        window->table.resized = resized;
        window->table.idle = idle;
        window->table.destroy = destroy;
        window->view = std::move(view);
        return &window->table;
    } catch (const std::exception &error) {
        host->log(host, NOVA_LOG_ERROR, error.what());
    } catch (...) {
        host->log(host, NOVA_LOG_ERROR, "the editor didn't open");
    }
    return nullptr;
}

const nova_editor kEditor = {
    sizeof(nova_editor),
    NOVA_EDITOR_ABI_VERSION,
    nullptr,
    create,
};

} // namespace
} // namespace nova_gain_cpp

// The one symbol the Rust side names (hidden from the binary's exports like the rest).
extern "C" const nova_editor *nova_native_gain_cpp_editor(void) { return &nova_gain_cpp::kEditor; }
