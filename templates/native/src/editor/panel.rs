//! The editor's state and logic, independent of the platform's view: what to draw, and
//! what the pointer does to the parameters.

use std::cell::{Cell, RefCell};

use nova::plugin::ProcessingFault;
use nova::prelude::EditorContext;

use crate::nova_generated::PARAMS;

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
const BANNER: Color = Color(0.62, 0.23, 0.18);
const BUTTON: Color = Color(0.78, 0.35, 0.28);
const TEXT: Color = Color(0.92, 0.92, 0.94);
const MARGIN: f64 = 16.0;
/// The banner's padding, font sizes and Reload button.
const PADDING: f64 = 8.0;
const TEXT_SIZE: f64 = 12.0;
const MESSAGE_SIZE: f64 = 11.0;
const BUTTON_SIZE: (f64, f64) = (72.0, 24.0);

/// A drag in progress: which fader, and the pointer's height and the fader's value when
/// it started.
#[derive(Debug, Clone, Copy)]
struct Drag {
    fader: usize,
    y: f64,
    value: f64,
}

pub(crate) struct Panel {
    context: EditorContext,
    /// The parameters with a fader (every one but bypass), by index.
    params: Vec<usize>,
    /// Each fader's value as a 0..1 control position.
    values: RefCell<Vec<f64>>,
    drag: Cell<Option<Drag>>,
    /// The processor stopped, and the panic's text in debug builds.
    fault: RefCell<Option<ProcessingFault>>,
    banner: Cell<Option<Banner>>,
}

impl Panel {
    pub(crate) fn new(context: EditorContext) -> Self {
        let params: Vec<usize> = (0..PARAMS.len())
            .filter(|&index| !PARAMS[index].bypass)
            .collect();
        let values = params
            .iter()
            .map(|&index| context.param_normalized(index))
            .collect();
        let fault = context.fault();
        Self {
            context,
            params,
            values: RefCell::new(values),
            drag: Cell::new(None),
            fault: RefCell::new(fault),
            banner: Cell::new(None),
        }
    }

    /// Catches up with automation, presets, state loads and the processor stopping or
    /// coming back; true when the view needs redrawing.
    pub(crate) fn idle(&self) -> bool {
        let mut changed = false;
        self.context.drain_param_changes(|_, _| changed = true);
        if changed {
            let mut values = self.values.borrow_mut();
            for (value, &index) in values.iter_mut().zip(&self.params) {
                *value = self.context.param_normalized(index);
            }
        }
        if self.context.fault_changed() {
            *self.fault.borrow_mut() = self.context.fault();
            changed = true;
        }
        changed
    }

    /// The fader rectangles of a view `width` by `height`.
    fn faders(&self, width: f64, height: f64) -> impl Iterator<Item = Rect> {
        let count = self.params.len().max(1) as f64;
        let pitch = (width - MARGIN) / count;
        (0..self.params.len()).map(move |fader| Rect {
            x: MARGIN + pitch * fader as f64,
            y: MARGIN,
            width: (pitch - MARGIN).max(0.0),
            height: (height - 2.0 * MARGIN).max(0.0),
        })
    }

    /// The fader under `x`, if any.
    fn fader_at(&self, x: f64, width: f64) -> Option<usize> {
        self.faders(width, 0.0)
            .position(|rect| x >= rect.x && x < rect.x + rect.width)
    }

    /// What to draw in a view `width` by `height`.
    pub(crate) fn paint(&self, width: f64, height: f64) -> Scene {
        let background = Rect {
            x: 0.0,
            y: 0.0,
            width,
            height,
        };
        let values = self.values.borrow();
        let mut rects = vec![(background, BACKGROUND)];
        for (rect, value) in self.faders(width, height).zip(values.iter()) {
            let filled = Rect {
                y: rect.y + rect.height * (1.0 - value),
                height: rect.height * value,
                ..rect
            };
            rects.push((rect, TRACK));
            rects.push((filled, FADER));
        }
        let mut scene = Scene {
            fills: rects,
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

    /// Whether `(x, y)` is on the banner, and so not on the faders beneath it.
    fn on_banner(&self, x: f64, y: f64) -> bool {
        self.banner
            .get()
            .is_some_and(|banner| banner.area.contains(x, y))
    }

    /// The left button went down at `(x, y)` in a view `width` wide: Reload on the
    /// banner's button asks the host to restart the plugin, the rest of the banner takes
    /// no clicks, and on a fader a gesture starts.
    pub(crate) fn press(&self, x: f64, y: f64, width: f64) {
        if let Some(banner) = self.banner.get()
            && banner.area.contains(x, y)
        {
            if banner.reload.contains(x, y) {
                self.context.request_reload();
            }
            return;
        }
        let Some(fader) = self.fader_at(x, width) else {
            return;
        };
        let value = self.values.borrow()[fader];
        self.drag.set(Some(Drag { fader, y, value }));
        self.context.begin_edit(self.params[fader]);
    }

    /// The pointer moved to `y` while pressed, in a view `height` tall; true when the view
    /// needs redrawing.
    pub(crate) fn drag_to(&self, y: f64, height: f64) -> bool {
        let Some(drag) = self.drag.get() else {
            return false;
        };
        let index = self.params[drag.fader];
        let travel = (height - 2.0 * MARGIN).max(1.0);
        let value = (drag.value + (drag.y - y) / travel).clamp(0.0, 1.0);
        self.context.set_param_normalized(index, value);
        self.values.borrow_mut()[drag.fader] = self.context.param_normalized(index);
        true
    }

    /// The left button went up: the gesture ends.
    pub(crate) fn release(&self) {
        if let Some(drag) = self.drag.take() {
            self.context.end_edit(self.params[drag.fader]);
        }
    }

    /// A double-click at `(x, y)`: off the banner, that fader's parameter goes back to its
    /// default.
    pub(crate) fn reset(&self, x: f64, y: f64, width: f64) {
        self.release();
        if self.on_banner(x, y) {
            return;
        }
        if let Some(fader) = self.fader_at(x, width) {
            let index = self.params[fader];
            self.context.reset_param(index);
            self.values.borrow_mut()[fader] = self.context.param_normalized(index);
        }
    }

    /// A right-click at `(x, y)`: the host's menu for the parameter there.
    pub(crate) fn context_menu(&self, x: f64, y: f64, width: f64) {
        if self.on_banner(x, y) {
            return;
        }
        if let Some(fader) = self.fader_at(x, width) {
            self.context.show_param_menu(self.params[fader], x, y);
        }
    }
}

impl Drop for Panel {
    /// A view closed mid-drag still ends its gesture.
    fn drop(&mut self) {
        self.release();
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
    use crate::nova_generated::PLUGIN;

    const SIZE: (f64, f64) = (480.0, 320.0);

    fn label(scene: &Scene, text: &str) -> Option<Rect> {
        scene
            .labels
            .iter()
            .find(|label| label.text == text)
            .map(|label| label.rect)
    }

    #[test]
    fn a_stopped_processor_shows_the_banner_until_the_restart() {
        let host = EditorTestHost::new(&PLUGIN);
        let panel = Panel::new(host.context());
        assert!(panel.paint(SIZE.0, SIZE.1).labels.is_empty());

        host.stop_processor(Some("index out of bounds"));
        assert!(panel.idle(), "the fault redraws");
        let scene = panel.paint(SIZE.0, SIZE.1);
        assert!(label(&scene, STOPPED).is_some());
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
    fn reload_asks_for_the_restart() {
        let host = EditorTestHost::new(&PLUGIN);
        let panel = Panel::new(host.context());
        host.stop_processor(None);
        panel.idle();
        let reload = label(&panel.paint(SIZE.0, SIZE.1), "Reload").expect("a Reload button");
        panel.press(reload.x + 1.0, reload.y + 1.0, SIZE.0);
        panel.release();
        assert_eq!(host.restarts_requested(), 1);
        // Elsewhere on the banner: nothing.
        panel.press(SIZE.0 - 1.0, reload.y + 1.0, SIZE.0);
        assert!(!panel.drag_to(0.0, SIZE.1));
        panel.release();
        assert_eq!(host.restarts_requested(), 1);
    }
}
