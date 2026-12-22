// The platform's view: a child of the host's window that draws the panel and passes it
// mouse events.
#pragma once

#include <memory>

#include "nova_editor.h"
#include "panel.h"

namespace nova_gain_cpp {

class View {
public:
    virtual ~View() = default;
    virtual void resized(nova_size size, double scale) = 0;
    virtual void idle() = 0;
};

// Opens the view in `parent`; null (logged through the panel's host) when it can't.
std::unique_ptr<View> open_view(const nova_parent_window &parent, nova_size size, double scale,
                                std::unique_ptr<Panel> panel);

} // namespace nova_gain_cpp
