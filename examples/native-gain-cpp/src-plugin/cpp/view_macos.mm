// The editor on macOS: an NSView subclass, made at run time, that draws the panel's
// rectangles and text and passes it mouse events. Objective-C++ with ARC.
//
// The class is registered under a name carrying this binary's address: Objective-C class
// names are process-wide, and the VST3 and AU builds of one plugin (or two versions of
// it) can share a process, where the runtime would keep the first class of a name.
#import <AppKit/AppKit.h>
#include <objc/runtime.h>

#include <cstdint>
#include <cstdio>
#include <memory>

#include "view.h"

namespace nova_gain_cpp {
namespace {

constexpr const char *kPanelIvar = "novaPanel";

// The panel a view of our class draws, or null once its editor closed (a host may keep
// the view a little longer).
Panel *panel_of(id view) {
    Ivar ivar = class_getInstanceVariable(object_getClass(view), kPanelIvar);
    return ivar ? *reinterpret_cast<Panel **>(reinterpret_cast<char *>((__bridge void *)view) +
                                              ivar_getOffset(ivar))
                : nullptr;
}

void set_panel(id view, Panel *panel) {
    Ivar ivar = class_getInstanceVariable(object_getClass(view), kPanelIvar);
    if (ivar) {
        *reinterpret_cast<Panel **>(reinterpret_cast<char *>((__bridge void *)view) + ivar_getOffset(ivar)) =
            panel;
    }
}

NSPoint location(NSView *view, NSEvent *event) {
    return [view convertPoint:[event locationInWindow] fromView:nil];
}

BOOL yes(id, SEL) { return YES; }

BOOL accepts_first_mouse(id, SEL, NSEvent *) { return YES; }

NSColor *ns_color(Color color) {
    return [NSColor colorWithSRGBRed:color.red green:color.green blue:color.blue alpha:1.0];
}

NSRect ns_rect(Rect rect) { return NSMakeRect(rect.x, rect.y, rect.width, rect.height); }

// Draws `label` in the system font: AppKit wraps it in its rectangle (the view is flipped,
// so from the top) and clips it there, or it is centred on one line.
void draw_label(const Label &label) {
    NSString *text = [NSString stringWithUTF8String:label.text.c_str()];
    if (!text) {
        return;
    }
    NSDictionary *attributes = @{
        NSFontAttributeName : [NSFont systemFontOfSize:label.size],
        NSForegroundColorAttributeName : ns_color(label.color),
    };
    if (label.centered) {
        const NSSize size = [text sizeWithAttributes:attributes];
        const Rect rect = label.rect;
        [text drawAtPoint:NSMakePoint(rect.x + (rect.width - size.width) / 2.0,
                                      rect.y + (rect.height - size.height) / 2.0)
           withAttributes:attributes];
    } else {
        [text drawInRect:ns_rect(label.rect) withAttributes:attributes];
    }
}

void draw_rect(id self, SEL, NSRect) {
    Panel *panel = panel_of(self);
    if (!panel) {
        return;
    }
    const NSRect bounds = [(NSView *)self bounds];
    const Scene scene = panel->paint(bounds.size.width, bounds.size.height);
    for (const Fill &fill : scene.fills) {
        [ns_color(fill.color) setFill];
        NSRectFill(ns_rect(fill.rect));
    }
    for (const Label &label : scene.labels) {
        draw_label(label);
    }
}

void mouse_down(id self, SEL, NSEvent *event) {
    if (Panel *panel = panel_of(self)) {
        const NSPoint at = location(self, event);
        if ([event clickCount] == 2) {
            panel->double_click(at.x, at.y);
        } else {
            panel->press(at.x, at.y);
        }
        [(NSView *)self setNeedsDisplay:YES];
    }
}

void mouse_dragged(id self, SEL, NSEvent *event) {
    if (Panel *panel = panel_of(self)) {
        if (panel->drag_to(location(self, event).y, [(NSView *)self bounds].size.height)) {
            [(NSView *)self setNeedsDisplay:YES];
        }
    }
}

void mouse_up(id self, SEL, NSEvent *) {
    if (Panel *panel = panel_of(self)) {
        panel->release();
    }
}

void right_mouse_down(id self, SEL, NSEvent *event) {
    if (Panel *panel = panel_of(self)) {
        const NSPoint at = location(self, event);
        panel->context_menu(at.x, at.y);
    }
}

const char *types_of(SEL selector) {
    return method_getTypeEncoding(class_getInstanceMethod([NSView class], selector));
}

// The view class, registered once per loaded copy of the plugin.
Class view_class() {
    static const Class registered = [] {
        static const char marker = 0;
        char name[64];
        std::snprintf(name, sizeof name, "NovaNativeGainCppView_%lx",
                      static_cast<unsigned long>(reinterpret_cast<uintptr_t>(&marker)));
        Class cls = objc_allocateClassPair([NSView class], name, 0);
        if (!cls) {
            return Class(nil);
        }
        class_addIvar(cls, kPanelIvar, sizeof(Panel *), alignof(Panel *) == 8 ? 3 : 2, "^v");
        class_addMethod(cls, @selector(isFlipped), (IMP)yes, types_of(@selector(isFlipped)));
        class_addMethod(cls, @selector(acceptsFirstMouse:), (IMP)accepts_first_mouse,
                        types_of(@selector(acceptsFirstMouse:)));
        class_addMethod(cls, @selector(drawRect:), (IMP)draw_rect, types_of(@selector(drawRect:)));
        class_addMethod(cls, @selector(mouseDown:), (IMP)mouse_down, types_of(@selector(mouseDown:)));
        class_addMethod(cls, @selector(mouseDragged:), (IMP)mouse_dragged, types_of(@selector(mouseDragged:)));
        class_addMethod(cls, @selector(mouseUp:), (IMP)mouse_up, types_of(@selector(mouseUp:)));
        class_addMethod(cls, @selector(rightMouseDown:), (IMP)right_mouse_down,
                        types_of(@selector(rightMouseDown:)));
        objc_registerClassPair(cls);
        return cls;
    }();
    return registered;
}

class MacView final : public View {
public:
    MacView(NSView *view, std::unique_ptr<Panel> panel) : view_(view), panel_(std::move(panel)) {
        set_panel(view_, panel_.get());
    }

    ~MacView() override {
        [view_ removeFromSuperview];
        set_panel(view_, nullptr);
    }

    void resized(nova_size size, double) override {
        [view_ setFrame:NSMakeRect(0, 0, size.width, size.height)];
    }

    void idle() override {
        if (panel_->idle()) {
            [view_ setNeedsDisplay:YES];
        }
    }

private:
    NSView *view_;
    std::unique_ptr<Panel> panel_;
};

} // namespace

std::unique_ptr<View> open_view(const nova_parent_window &parent, nova_size size, double,
                                std::unique_ptr<Panel> panel) {
    const nova_editor_host *host = panel->host();
    if (parent.api != NOVA_WINDOW_COCOA || !parent.view) {
        host->log(host, NOVA_LOG_ERROR, "the host's parent isn't an NSView");
        return nullptr;
    }
    Class cls = view_class();
    if (!cls) {
        host->log(host, NOVA_LOG_ERROR, "the editor's view class couldn't be registered");
        return nullptr;
    }
    NSView *view = [[cls alloc] initWithFrame:NSMakeRect(0, 0, size.width, size.height)];
    [(__bridge NSView *)parent.view addSubview:view];
    return std::make_unique<MacView>(view, std::move(panel));
}

} // namespace nova_gain_cpp
