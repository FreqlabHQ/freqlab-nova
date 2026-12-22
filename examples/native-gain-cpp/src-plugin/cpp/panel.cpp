#include "panel.h"

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstring>

namespace nova_gain_cpp {
namespace {

constexpr Color kBackground{0.11, 0.11, 0.12};
constexpr Color kTrack{0.22, 0.22, 0.24};
constexpr Color kFader{0.93, 0.62, 0.22};
constexpr Color kMeter{0.36, 0.78, 0.47};
constexpr Color kBanner{0.62, 0.23, 0.18};
constexpr Color kButton{0.78, 0.35, 0.28};
constexpr Color kText{0.92, 0.92, 0.94};
constexpr double kMargin = 16.0;
// The banner's padding, font sizes and Reload button.
constexpr double kPadding = 8.0;
constexpr double kTextSize = 12.0;
constexpr double kMessageSize = 11.0;
constexpr double kButtonWidth = 72.0;
constexpr double kButtonHeight = 24.0;
// The meter's floor: -60 dBFS reads as empty.
constexpr double kMeterFloorDb = -60.0;
// A double-click glides the gain home in this many steps of kGlideStep (120 ms).
constexpr int kGlideSteps = 30;
constexpr std::chrono::milliseconds kGlideStep{4};

// The index of the parameter plugin.toml calls `key` (0 if there is none), with its
// description in `info`.
uint32_t param_index(const nova_editor_host *host, const char *key, nova_param_info *info) {
    const uint32_t count = host->param_count(host);
    for (uint32_t index = 0; index < count; ++index) {
        *info = nova_param_info{};
        info->struct_size = sizeof *info;
        if (host->param_info(host, index, info) && std::strcmp(info->key, key) == 0) {
            return index;
        }
    }
    host->param_info(host, 0, info);
    return 0;
}

Rect filled(Rect rect, double amount) {
    return Rect{rect.x, rect.y + rect.height * (1.0 - amount), rect.width, rect.height * amount};
}

bool contains(Rect rect, double x, double y) {
    return x >= rect.x && x < rect.x + rect.width && y >= rect.y && y < rect.y + rect.height;
}

} // namespace

const char *const kStopped = "Stopped processing after an internal error; audio muted.";

Glide::Glide(const nova_editor_handle *handle, uint32_t gain, double home) : handle_(handle) {
    thread_ = std::thread([this, gain, home] {
        const double from = handle_->param_value(handle_, gain);
        handle_->begin_edit(handle_, gain);
        for (int step = 1; step <= kGlideSteps; ++step) {
            std::this_thread::sleep_for(kGlideStep);
            if (stop_.load(std::memory_order_acquire)) {
                break;
            }
            const double t = static_cast<double>(step) / kGlideSteps;
            handle_->set_param(handle_, gain, from + (home - from) * t);
        }
        handle_->end_edit(handle_, gain);
    });
}

Glide::~Glide() {
    stop_.store(true, std::memory_order_release);
    thread_.join();
    handle_->release(handle_);
}

Panel::Panel(const nova_editor_host *host) : host_(host), level_tag_(nova_message_tag("level")) {
    nova_param_info gain{};
    gain_ = param_index(host, "gain", &gain);
    gain_default_ = gain.default_value;
    position_ = host_->param_normalized(host_, gain_);
    has_fault_ = NOVA_EDITOR_HOST_HAS(host_, request_reload);
    read_fault();
}

Panel::~Panel() {
    release();
    glide_.reset();
}

bool Panel::idle() {
    // Read rather than drained: automation and the glide's edits both show.
    const double position = host_->param_normalized(host_, gain_);
    bool changed = position != position_;
    position_ = position;

    struct Peak {
        uint32_t tag;
        bool received;
        float value;
    } peak{level_tag_, false, 0.0f};
    host_->drain_messages(host_, &peak, [](void *context, const nova_message *message) {
        auto *peak = static_cast<Peak *>(context);
        if (message->tag == peak->tag) {
            peak->received = true;
            peak->value = message->values[0];
        }
    });
    double level = level_ * 0.85;
    if (peak.received) {
        const double db = 20.0 * std::log10(std::max(static_cast<double>(peak.value), 1e-6));
        level = std::clamp((db - kMeterFloorDb) / -kMeterFloorDb, 0.0, 1.0);
    }
    if (std::abs(level - level_) > 1e-3) {
        level_ = level;
        changed = true;
    }
    if (has_fault_ && host_->fault_changed(host_)) {
        read_fault();
        changed = true;
    }
    return changed;
}

void Panel::read_fault() {
    faulted_ = has_fault_ && host_->processor_faulted(host_);
    fault_message_.clear();
    if (!faulted_) {
        return;
    }
    const size_t length = host_->fault_message(host_, nullptr, 0);
    if (length > 0) {
        fault_message_.resize(length + 1);
        host_->fault_message(host_, fault_message_.data(), fault_message_.size());
        fault_message_.resize(length);
    }
}

Scene Panel::paint(double width, double height) {
    const double inner_height = std::max(height - 2.0 * kMargin, 0.0);
    const Rect fader{kMargin, kMargin, std::max(width * 0.6 - 1.5 * kMargin, 0.0), inner_height};
    const Rect meter{fader.x + fader.width + kMargin, kMargin,
                     std::max(width - fader.width - 3.0 * kMargin, 0.0), inner_height};
    Scene scene;
    scene.fills = {
        {Rect{0.0, 0.0, width, height}, kBackground},
        {fader, kTrack},
        {filled(fader, position_), kFader},
        {meter, kTrack},
        {filled(meter, level_), kMeter},
    };
    banner_.reset();
    if (faulted_) {
        banner_ = add_banner(width, scene);
    }
    return scene;
}

Panel::Banner Panel::add_banner(double width, Scene &scene) const {
    const double inner = std::max(width - 2.0 * kPadding, 0.0);
    double y = kPadding;
    auto label = [&](const std::string &text, double size) {
        const Rect rect{kPadding, y, inner, 3.0 * size * 1.25};
        scene.labels.push_back(Label{text, rect, size, kText, false});
        y += rect.height;
    };
    label(kStopped, kTextSize);
    if (!fault_message_.empty()) {
        label(fault_message_, kMessageSize);
    }
    const Rect reload{kPadding, y + kPadding / 2.0, kButtonWidth, kButtonHeight};
    const Rect area{0.0, 0.0, width, reload.y + reload.height + kPadding};
    scene.fills.push_back(Fill{area, kBanner});
    scene.fills.push_back(Fill{reload, kButton});
    scene.labels.push_back(Label{"Reload", reload, kTextSize, kText, true});
    return Banner{area, reload};
}

bool Panel::on_banner(double x, double y) const { return banner_ && contains(banner_->area, x, y); }

void Panel::press(double x, double y) {
    if (on_banner(x, y)) {
        if (contains(banner_->reload, x, y)) {
            host_->request_reload(host_);
        }
        return;
    }
    glide_.reset();
    position_ = host_->param_normalized(host_, gain_);
    dragging_ = true;
    drag_y_ = y;
    drag_position_ = position_;
    host_->begin_edit(host_, gain_);
}

bool Panel::drag_to(double y, double height) {
    if (!dragging_) {
        return false;
    }
    const double travel = std::max(height - 2.0 * kMargin, 1.0);
    const double position = std::clamp(drag_position_ + (drag_y_ - y) / travel, 0.0, 1.0);
    host_->set_param_normalized(host_, gain_, position);
    position_ = host_->param_normalized(host_, gain_);
    return true;
}

void Panel::release() {
    if (dragging_) {
        dragging_ = false;
        host_->end_edit(host_, gain_);
    }
}

void Panel::double_click(double x, double y) {
    if (on_banner(x, y)) {
        return;
    }
    release();
    glide_.reset();
    // Without a handle there is no thread to glide on: the gain resets at once.
    const nova_editor_handle *handle = host_->new_handle(host_);
    if (handle != nullptr) {
        try {
            glide_ = std::make_unique<Glide>(handle, gain_, gain_default_);
            return;
        } catch (...) {
            // No thread could start; the glide never took the handle.
            handle->release(handle);
        }
    }
    host_->reset_param(host_, gain_);
    position_ = host_->param_normalized(host_, gain_);
}

void Panel::context_menu(double x, double y) { host_->show_param_menu(host_, gain_, x, y); }

} // namespace nova_gain_cpp
