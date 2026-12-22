//! The editor's state and logic, independent of the platform's view: what to draw, and
//! what the pointer does to the gain. While the processor is stopped (the DSP panicked), a
//! banner with a Reload button covers the top.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use nova::plugin::ProcessingFault;

use crate::LEVEL;
use crate::nova_generated::{self, param_index};

/// An sRGB colour, 0..1 per channel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Color(pub(crate) f64, pub(crate) f64, pub(crate) f64);

/// A rectangle in logical pixels, from the editor's top left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rect {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

impl Rect {
    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
}

/// Text in `rect`: wrapped at spaces from its top left (lines past its bottom are left
/// out), or, `centered`, on one line in its middle. `size` is the font's, in logical
/// pixels.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Label {
    pub(crate) text: String,
    pub(crate) rect: Rect,
    pub(crate) size: f64,
    pub(crate) color: Color,
    pub(crate) centered: bool,
}

/// What the view draws: the rectangles back to front, then the labels over them.
#[derive(Debug, Default)]
pub(crate) struct Scene {
    pub(crate) fills: Vec<(Rect, Color)>,
    pub(crate) labels: Vec<Label>,
}

/// Where the banner was last drawn, for the pointer.
#[derive(Debug, Clone, Copy)]
struct Banner {
    area: Rect,
    reload: Rect,
}

/// The banner's sentence while the processor is stopped.
pub(crate) const STOPPED: &str = "Stopped processing after an internal error; audio muted.";

const BACKGROUND: Color = Color(0.11, 0.11, 0.12);
const TRACK: Color = Color(0.22, 0.22, 0.24);
const FADER: Color = Color(0.93, 0.62, 0.22);
const METER: Color = Color(0.36, 0.78, 0.47);
const BANNER: Color = Color(0.62, 0.23, 0.18);
const BUTTON: Color = Color(0.78, 0.35, 0.28);
const TEXT: Color = Color(0.92, 0.92, 0.94);
const MARGIN: f64 = 16.0;
/// The banner's padding, font sizes and Reload button.
const PADDING: f64 = 8.0;
const TEXT_SIZE: f64 = 12.0;
const MESSAGE_SIZE: f64 = 11.0;
const BUTTON_SIZE: (f64, f64) = (72.0, 24.0);
/// The meter's floor: -60 dBFS reads as empty.
const METER_FLOOR_DB: f32 = -60.0;
/// A double-click glides the gain home in this many steps of [`GLIDE_STEP`] (120 ms).
const GLIDE_STEPS: u32 = 30;
const GLIDE_STEP: Duration = Duration::from_millis(4);

/// What a drag started from: the pointer's height and the gain's control position.
#[derive(Debug, Clone, Copy)]
struct Drag {
    y: f64,
    value: f64,
}

/// The glide back to the default gain, on a thread of its own: the edits come from there
/// through an [`EditorHandle`](nova::plugin::EditorHandle), as they would from a toolkit
/// that runs the editor on its own thread, and step every 4 ms rather than with the view's
/// 30 Hz idle.
struct Glide {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Glide {
    fn start(editor: nova::plugin::EditorHandle) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let gain = &nova_generated::PARAMS[param_index::GAIN];
            let from = editor.param_normalized(param_index::GAIN);
            let home = gain.normalize(gain.default);
            editor.begin_edit(param_index::GAIN);
            for step in 1..=GLIDE_STEPS {
                std::thread::sleep(GLIDE_STEP);
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                let t = f64::from(step) / f64::from(GLIDE_STEPS);
                editor.set_param_normalized(param_index::GAIN, from + (home - from) * t);
            }
            editor.end_edit(param_index::GAIN);
        });
        Self { stop, thread }
    }

    /// Stops the glide where it is (its gesture ends) and waits for its thread.
    fn stop(self) {
        self.stop.store(true, Ordering::Release);
        // A panic on the glide's thread already reached the log; the editor carries on.
        let _ = self.thread.join();
    }
}

/// The editor's state and logic, independent of the platform's view.
pub(crate) struct Panel {
    context: nova::plugin::EditorContext,
    /// The gain as a 0..1 control position.
    gain: Cell<f64>,
    /// The meter, 0..1.
    level: Cell<f64>,
    drag: Cell<Option<Drag>>,
    glide: RefCell<Option<Glide>>,
    /// The processor stopped, and the panic's text in debug builds.
    fault: RefCell<Option<ProcessingFault>>,
    banner: Cell<Option<Banner>>,
}

impl Panel {
    pub(crate) fn new(context: nova::plugin::EditorContext) -> Self {
        let gain = context.param_normalized(param_index::GAIN);
        let fault = context.fault();
        Self {
            context,
            gain: Cell::new(gain),
            level: Cell::new(0.0),
            drag: Cell::new(None),
            glide: RefCell::new(None),
            fault: RefCell::new(fault),
            banner: Cell::new(None),
        }
    }

    /// Catches up with the plugin; true when the view needs redrawing.
    pub(crate) fn idle(&self) -> bool {
        // Read rather than drained: automation and the glide's edits both show.
        let gain = self.context.param_normalized(param_index::GAIN);
        let mut changed = gain != self.gain.get();
        self.gain.set(gain);
        let mut peak = None;
        self.context.drain_messages(|message| {
            if message.tag == LEVEL {
                peak = Some(message.values[0]);
            }
        });
        let level = peak.map_or(self.level.get() * 0.85, |peak| {
            let db = 20.0 * peak.max(1e-6).log10();
            f64::from(((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0))
        });
        if (level - self.level.get()).abs() > 1e-3 {
            self.level.set(level);
            changed = true;
        }
        if self.context.fault_changed() {
            *self.fault.borrow_mut() = self.context.fault();
            changed = true;
        }
        changed
    }

    /// What to draw in a view `width` by `height`.
    pub(crate) fn paint(&self, width: f64, height: f64) -> Scene {
        let inner_height = (height - 2.0 * MARGIN).max(0.0);
        let fader = Rect {
            x: MARGIN,
            y: MARGIN,
            width: (width * 0.6 - 1.5 * MARGIN).max(0.0),
            height: inner_height,
        };
        let meter = Rect {
            x: fader.x + fader.width + MARGIN,
            y: MARGIN,
            width: (width - fader.width - 3.0 * MARGIN).max(0.0),
            height: inner_height,
        };
        let filled = |rect: Rect, amount: f64| Rect {
            y: rect.y + rect.height * (1.0 - amount),
            height: rect.height * amount,
            ..rect
        };
        let mut scene = Scene {
            fills: vec![
                (
                    Rect {
                        x: 0.0,
                        y: 0.0,
                        width,
                        height,
                    },
                    BACKGROUND,
                ),
                (fader, TRACK),
                (filled(fader, self.gain.get()), FADER),
                (meter, TRACK),
                (filled(meter, self.level.get()), METER),
            ],
            labels: Vec::new(),
        };
        let banner = self
            .fault
            .borrow()
            .as_ref()
            .map(|fault| fault_banner(fault, width, &mut scene));
        self.banner.set(banner);
        scene
    }

    /// Whether `(x, y)` is on the banner, and so not on the fader beneath it.
    fn on_banner(&self, x: f64, y: f64) -> bool {
        self.banner
            .get()
            .is_some_and(|banner| banner.area.contains(x, y))
    }

    /// The left button went down at `(x, y)`: Reload on the banner's button asks the host
    /// to restart the plugin, the rest of the banner takes no clicks, and anywhere else a
    /// gesture starts.
    pub(crate) fn press(&self, x: f64, y: f64) {
        if let Some(banner) = self.banner.get()
            && banner.area.contains(x, y)
        {
            if banner.reload.contains(x, y) {
                self.context.request_reload();
            }
            return;
        }
        self.stop_glide();
        self.gain
            .set(self.context.param_normalized(param_index::GAIN));
        self.drag.set(Some(Drag {
            y,
            value: self.gain.get(),
        }));
        self.context.begin_edit(param_index::GAIN);
    }

    /// The pointer moved to `y` while pressed; true when the view needs redrawing.
    pub(crate) fn drag_to(&self, y: f64, height: f64) -> bool {
        let Some(drag) = self.drag.get() else {
            return false;
        };
        let travel = (height - 2.0 * MARGIN).max(1.0);
        let value = (drag.value + (drag.y - y) / travel).clamp(0.0, 1.0);
        self.context.set_param_normalized(param_index::GAIN, value);
        self.gain
            .set(self.context.param_normalized(param_index::GAIN));
        true
    }

    /// The left button went up: the gesture ends.
    pub(crate) fn release(&self) {
        if self.drag.take().is_some() {
            self.context.end_edit(param_index::GAIN);
        }
    }

    /// A double-click at `(x, y)`: off the banner, the gain glides back to its default, as
    /// one gesture.
    pub(crate) fn double_click(&self, x: f64, y: f64) {
        if self.on_banner(x, y) {
            return;
        }
        self.release();
        self.stop_glide();
        *self.glide.borrow_mut() = Some(Glide::start(self.context.handle()));
    }

    fn stop_glide(&self) {
        if let Some(glide) = self.glide.borrow_mut().take() {
            glide.stop();
        }
    }

    /// A right-click at `(x, y)`: the host's menu for the gain.
    pub(crate) fn context_menu(&self, x: f64, y: f64) {
        self.context.show_param_menu(param_index::GAIN, x, y);
    }
}

impl Drop for Panel {
    /// A view closed mid-drag or mid-glide still ends its gesture.
    fn drop(&mut self) {
        self.release();
        self.stop_glide();
    }
}

/// Adds the banner for `fault` across the top of a view `width` wide: the sentence, the
/// panic's text (debug builds) and the Reload button.
fn fault_banner(fault: &ProcessingFault, width: f64, scene: &mut Scene) -> Banner {
    let line = |size: f64| size * 1.25;
    let inner = (width - 2.0 * PADDING).max(0.0);
    let mut label = |text: &str, y: f64, size: f64| {
        let rect = Rect {
            x: PADDING,
            y,
            width: inner,
            height: 3.0 * line(size),
        };
        scene.labels.push(Label {
            text: text.to_string(),
            rect,
            size,
            color: TEXT,
            centered: false,
        });
        y + rect.height
    };
    let mut y = label(STOPPED, PADDING, TEXT_SIZE);
    if let Some(message) = &fault.message {
        y = label(message, y, MESSAGE_SIZE);
    }
    let reload = Rect {
        x: PADDING,
        y: y + PADDING / 2.0,
        width: BUTTON_SIZE.0,
        height: BUTTON_SIZE.1,
    };
    let area = Rect {
        x: 0.0,
        y: 0.0,
        width,
        height: reload.y + reload.height + PADDING,
    };
    scene.fills.push((area, BANNER));
    scene.fills.push((reload, BUTTON));
    scene.labels.push(Label {
        text: "Reload".to_string(),
        rect: reload,
        size: TEXT_SIZE,
        color: TEXT,
        centered: true,
    });
    Banner { area, reload }
}

#[cfg(test)]
mod tests {
    use nova::plugin::testing::EditorTestHost;

    use super::*;

    const SIZE: (f64, f64) = (320.0, 220.0);

    fn host() -> EditorTestHost {
        EditorTestHost::new(&nova_generated::PLUGIN)
    }

    fn label(scene: &Scene, text: &str) -> Option<Rect> {
        scene
            .labels
            .iter()
            .find(|label| label.text == text)
            .map(|label| label.rect)
    }

    #[test]
    fn a_stopped_processor_shows_the_banner_until_the_restart() {
        let host = host();
        let panel = Panel::new(host.context());
        assert!(panel.paint(SIZE.0, SIZE.1).labels.is_empty());

        host.stop_processor(Some("index out of bounds"));
        assert!(panel.idle(), "the fault redraws");
        let scene = panel.paint(SIZE.0, SIZE.1);
        assert!(label(&scene, STOPPED).is_some());
        assert!(label(&scene, "Reload").is_some());
        assert_eq!(
            label(&scene, "index out of bounds").is_some(),
            cfg!(debug_assertions),
            "the panic's text in debug builds only"
        );

        host.restart_processor();
        assert!(panel.idle());
        assert!(panel.paint(SIZE.0, SIZE.1).labels.is_empty());
    }

    #[test]
    fn reload_asks_for_the_restart_and_the_banner_takes_no_drag() {
        let host = host();
        let panel = Panel::new(host.context());
        host.stop_processor(None);
        panel.idle();
        let reload = label(&panel.paint(SIZE.0, SIZE.1), "Reload").expect("a Reload button");
        panel.press(reload.x + 1.0, reload.y + 1.0);
        panel.release();
        assert_eq!(host.restarts_requested(), 1);

        // Beside the button, still on the banner.
        panel.press(SIZE.0 - 1.0, reload.y + 1.0);
        assert!(!panel.drag_to(0.0, SIZE.1), "no gesture");
        panel.release();
        assert_eq!(host.restarts_requested(), 1);

        // Below the banner, on the fader.
        panel.press(MARGIN + 1.0, SIZE.1 - MARGIN - 1.0);
        assert!(panel.drag_to(SIZE.1 / 2.0, SIZE.1));
        panel.release();
    }
}
