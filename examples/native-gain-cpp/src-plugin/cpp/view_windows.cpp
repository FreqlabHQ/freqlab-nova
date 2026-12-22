// The editor on Windows: a child window of the host's, painted with GDI (its text with
// DrawTextW in Segoe UI). Win32 works in physical pixels and the panel in logical ones, so
// coordinates are divided by the scale the host reports.
//
// The window class is registered under a name carrying this module's address: class
// names are per process, and two copies of the plugin (VST3 and CLAP, or two versions)
// can share one. Windows keeps a DLL's classes when the DLL unloads, so the class lives
// only while a view does.
#ifndef NOMINMAX
#define NOMINMAX
#endif
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#include <windowsx.h>

#include <cmath>
#include <cstdint>
#include <cwchar>
#include <memory>
#include <string>

#include "view.h"

namespace nova_gain_cpp {
namespace {

// What the window procedure reaches through GWLP_USERDATA. Shared: each call of the
// window procedure holds it too, so it outlives a call the host closes the editor from
// (from the parameter menu, say).
struct WindowState : std::enable_shared_from_this<WindowState> {
    WindowState(std::unique_ptr<Panel> panel, double scale) : panel(std::move(panel)), scale(scale) {}

    std::unique_ptr<Panel> panel;
    double scale; // physical pixels per logical pixel
};

int physical(double logical, double scale) { return static_cast<int>(std::lround(logical * scale)); }

RECT physical_rect(Rect rect, double scale) {
    return RECT{physical(rect.x, scale), physical(rect.y, scale), physical(rect.x + rect.width, scale),
                physical(rect.y + rect.height, scale)};
}

COLORREF colorref(Color color) {
    auto channel = [](double value) {
        return static_cast<BYTE>(std::lround((value < 0 ? 0 : value > 1 ? 1 : value) * 255.0));
    };
    return RGB(channel(color.red), channel(color.green), channel(color.blue));
}

LRESULT CALLBACK window_proc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam);

// This module's instance (null when it wasn't found) and its window class name.
struct ModuleClass {
    HINSTANCE instance = nullptr;
    wchar_t name[64] = {};
};

const ModuleClass &module_class() {
    static const ModuleClass found = [] {
        ModuleClass result;
        if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                                reinterpret_cast<LPCWSTR>(&window_proc), &result.instance)) {
            result.instance = nullptr;
            return result;
        }
        std::swprintf(result.name, 64, L"NovaNativeGainCppView_%llx",
                      static_cast<unsigned long long>(reinterpret_cast<uintptr_t>(result.instance)));
        return result;
    }();
    return found;
}

// Registers the window class for a view about to open; false when it can't be.
bool register_class(const ModuleClass &cls) {
    WNDCLASSW description{};
    description.style = CS_DBLCLKS;
    description.lpfnWndProc = window_proc;
    description.hInstance = cls.instance;
    description.hCursor = LoadCursorW(nullptr, reinterpret_cast<LPCWSTR>(IDC_ARROW));
    description.lpszClassName = cls.name;
    if (RegisterClassW(&description) != 0) {
        return true;
    }
    // The name is taken: by another open view of this module, or by a copy of the plugin
    // that was unloaded from this address with a window still open, whose class outlived
    // it. Only a class with this window procedure can be used; one left behind points
    // into the old image, and is replaced if Windows lets it go.
    WNDCLASSW registered{};
    if (!GetClassInfoW(cls.instance, cls.name, &registered)) {
        return false;
    }
    if (registered.lpfnWndProc == window_proc) {
        return true;
    }
    // A class that still has a window stays, and this fails.
    return UnregisterClassW(cls.name, cls.instance) && RegisterClassW(&description) != 0;
}

// Unregisters the window class once no view uses it: while another view of this module
// is open, Windows refuses and the class stays for it.
void unregister_class(const ModuleClass &cls) { UnregisterClassW(cls.name, cls.instance); }

// `text` (UTF-8) as UTF-16.
std::wstring wide(const std::string &text) {
    const int length = MultiByteToWideChar(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), nullptr, 0);
    std::wstring result(static_cast<size_t>(length > 0 ? length : 0), L'\0');
    if (length > 0) {
        MultiByteToWideChar(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), result.data(), length);
    }
    return result;
}

// Draws `label` in Segoe UI at the view's scale: wrapped in its rectangle and clipped
// there (whole lines only), or centred on one line.
void draw_label(HDC dc, const Label &label, double scale) {
    HFONT font = CreateFontW(-physical(label.size, scale), 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE,
                             DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                             VARIABLE_PITCH | FF_SWISS, L"Segoe UI");
    HGDIOBJ previous = SelectObject(dc, font);
    SetTextColor(dc, colorref(label.color));
    SetBkMode(dc, TRANSPARENT);
    RECT area = physical_rect(label.rect, scale);
    const std::wstring text = wide(label.text);
    const UINT format = DT_NOPREFIX | (label.centered ? DT_CENTER | DT_VCENTER | DT_SINGLELINE
                                                      : DT_WORDBREAK | DT_EDITCONTROL);
    DrawTextW(dc, text.c_str(), static_cast<int>(text.size()), &area, format);
    SelectObject(dc, previous);
    DeleteObject(font);
}

void paint(HWND hwnd, const WindowState &state) {
    PAINTSTRUCT paint_info;
    HDC dc = BeginPaint(hwnd, &paint_info);
    RECT client;
    GetClientRect(hwnd, &client);
    const Scene scene = state.panel->paint(client.right / state.scale, client.bottom / state.scale);
    for (const Fill &fill : scene.fills) {
        const RECT area = physical_rect(fill.rect, state.scale);
        HBRUSH brush = CreateSolidBrush(colorref(fill.color));
        FillRect(dc, &area, brush);
        DeleteObject(brush);
    }
    for (const Label &label : scene.labels) {
        draw_label(dc, label, state.scale);
    }
    EndPaint(hwnd, &paint_info);
}

LRESULT CALLBACK window_proc(HWND hwnd, UINT message, WPARAM wparam, LPARAM lparam) {
    auto *attached = reinterpret_cast<WindowState *>(GetWindowLongPtrW(hwnd, GWLP_USERDATA));
    if (!attached) {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    const std::shared_ptr<WindowState> state = attached->shared_from_this();
    const double x = GET_X_LPARAM(lparam) / state->scale;
    const double y = GET_Y_LPARAM(lparam) / state->scale;
    Panel &panel = *state->panel;
    switch (message) {
    case WM_PAINT:
        paint(hwnd, *state);
        return 0;
    case WM_ERASEBKGND:
        return 1; // everything is painted in WM_PAINT
    case WM_LBUTTONDOWN:
        SetCapture(hwnd);
        panel.press(x, y);
        return 0;
    case WM_LBUTTONDBLCLK:
        panel.double_click(x, y);
        InvalidateRect(hwnd, nullptr, FALSE);
        return 0;
    case WM_MOUSEMOVE: {
        RECT client;
        GetClientRect(hwnd, &client);
        if (panel.drag_to(y, client.bottom / state->scale)) {
            InvalidateRect(hwnd, nullptr, FALSE);
        }
        return 0;
    }
    case WM_LBUTTONUP:
        ReleaseCapture(); // WM_CAPTURECHANGED follows
        return 0;
    case WM_CAPTURECHANGED:
        // The capture is gone: released above, or taken away mid-drag (another window
        // came forward), when no button-up arrives. Either way the gesture ends here.
        panel.release();
        return 0;
    case WM_RBUTTONUP:
        panel.context_menu(x, y);
        return 0;
    default:
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
}

class Win32View final : public View {
public:
    Win32View(HWND hwnd, std::shared_ptr<WindowState> state) : hwnd_(hwnd), state_(std::move(state)) {
        SetWindowLongPtrW(hwnd_, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(state_.get()));
    }

    ~Win32View() override {
        SetWindowLongPtrW(hwnd_, GWLP_USERDATA, 0);
        DestroyWindow(hwnd_);
        unregister_class(module_class());
    }

    void resized(nova_size size, double scale) override {
        state_->scale = scale;
        SetWindowPos(hwnd_, nullptr, 0, 0, physical(size.width, scale), physical(size.height, scale),
                     SWP_NOZORDER | SWP_NOMOVE | SWP_NOACTIVATE);
        InvalidateRect(hwnd_, nullptr, FALSE);
    }

    void idle() override {
        if (state_->panel->idle()) {
            InvalidateRect(hwnd_, nullptr, FALSE);
        }
    }

private:
    HWND hwnd_;
    std::shared_ptr<WindowState> state_;
};

} // namespace

std::unique_ptr<View> open_view(const nova_parent_window &parent, nova_size size, double scale,
                                std::unique_ptr<Panel> panel) {
    const nova_editor_host *host = panel->host();
    if (parent.api != NOVA_WINDOW_WIN32 || !parent.view) {
        host->log(host, NOVA_LOG_ERROR, "the host's parent isn't an HWND");
        return nullptr;
    }
    const ModuleClass &cls = module_class();
    if (!cls.instance) {
        host->log(host, NOVA_LOG_ERROR, "the plugin's module wasn't found");
        return nullptr;
    }
    if (!register_class(cls)) {
        host->log(host, NOVA_LOG_ERROR, "the editor's window class couldn't be registered");
        return nullptr;
    }
    HWND hwnd = CreateWindowExW(0, cls.name, nullptr, WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS, 0, 0,
                                physical(size.width, scale), physical(size.height, scale),
                                static_cast<HWND>(parent.view), nullptr, cls.instance, nullptr);
    if (!hwnd) {
        unregister_class(cls);
        host->log(host, NOVA_LOG_ERROR, "CreateWindowExW failed");
        return nullptr;
    }
    return std::make_unique<Win32View>(hwnd, std::make_shared<WindowState>(std::move(panel), scale));
}

} // namespace nova_gain_cpp
