//! The editor: an egui app in a baseview child window of the host's view, drawn with
//! OpenGL.
//!
//! baseview runs the window on a thread of its own on Linux, so the app is `Send` and
//! reads and edits the gain through an [`EditorHandle`]. The [`EditorWindow`] stays on the
//! GUI thread with the [`EditorContext`]: its `idle` drains the DSP's meter messages and
//! wakes the window when the meter or the gain (automation, a preset) moved, or the
//! processor stopped or came back, so egui draws only when something changed.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use egui::{Align2, Color32, FontId, Rect, Sense, pos2, vec2};
use egui_baseview::baseview::{Window, WindowWaker};
use egui_baseview::{EguiWindow, EguiWindowSettings, Frame};
use nova::plugin::native_editor::window_size;
use nova::plugin::{
    EditorContext, EditorHandle, EditorWindow, LogicalSize, ParentWindow, ProcessingFault,
};

use crate::LEVEL;
use crate::nova_generated::param_index;

const BACKGROUND: Color32 = Color32::from_rgb(28, 28, 31);
const TRACK: Color32 = Color32::from_rgb(56, 56, 61);
const FADER: Color32 = Color32::from_rgb(237, 158, 56);
const METER: Color32 = Color32::from_rgb(92, 199, 120);
const TEXT: Color32 = Color32::from_rgb(235, 235, 240);
const BANNER: Color32 = Color32::from_rgb(158, 59, 46);
const MARGIN: f32 = 16.0;
/// The meter's floor: -60 dBFS reads as empty.
const METER_FLOOR_DB: f32 = -60.0;

/// Opens an egui window for each time the host shows the editor.
pub(crate) struct EguiEditor;

impl nova::plugin::Editor for EguiEditor {
    fn open(
        &self,
        parent: ParentWindow,
        size: LogicalSize<f64>,
        scale: f64,
        context: EditorContext,
    ) -> Result<Box<dyn EditorWindow>, Box<dyn std::error::Error>> {
        let meter = Arc::new(Meter::default());
        let app = GainApp {
            editor: context.handle(),
            meter: meter.clone(),
            drag: None,
            reload_asked: false,
        };
        let settings = EguiWindowSettings::new()
            .with_size(window_size(size, scale))
            .with_fallback_scale_factor(scale)
            .with_parent(&parent);
        let window = EguiWindow::create_with_host(settings, app, None)?;
        // baseview makes a child window hidden on Windows and X11.
        window.show()?;
        Ok(Box::new(GainWindow {
            waker: window.waker(),
            window,
            gain: context.param_normalized(param_index::GAIN),
            context,
            meter,
        }))
    }
}

/// The open editor. Dropping it drops the baseview window, which closes it and drops the
/// app.
struct GainWindow {
    window: Window,
    waker: WindowWaker,
    context: EditorContext,
    meter: Arc<Meter>,
    /// The gain's control position at the last `idle`.
    gain: f64,
}

impl EditorWindow for GainWindow {
    fn resized(&mut self, size: LogicalSize<f64>, scale: f64) {
        let resized = self
            .window
            .suggest_fallback_scale_factor(scale)
            .and_then(|()| self.window.resize(window_size(size, scale)));
        if let Err(error) = resized {
            log::warn!("Nova Egui Gain: the editor didn't resize: {error}");
        }
    }

    fn idle(&mut self) {
        // Read rather than drained: the app's own edits and automation both show.
        let gain = self.context.param_normalized(param_index::GAIN);
        let mut moved = gain != self.gain;
        self.gain = gain;
        let mut peak = None;
        self.context.drain_messages(|message| {
            if message.tag == LEVEL {
                peak = Some(message.values[0]);
            }
        });
        moved |= self.meter.update(peak);
        moved |= self.context.fault_changed();
        if moved {
            self.waker.request_redraw();
        }
    }
}

/// The meter, 0..1, as `f32` bits: `idle` writes it on the GUI thread and the app reads it
/// on the window's.
#[derive(Default)]
struct Meter(AtomicU32);

impl Meter {
    fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    /// Shows a block's `peak` (linear), or falls back when no block arrived; true when it
    /// moved enough to redraw.
    fn update(&self, peak: Option<f32>) -> bool {
        let level = peak.map_or(self.get() * 0.85, |peak| {
            let db = 20.0 * peak.max(1e-6).log10();
            ((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0)
        });
        let moved = (level - self.get()).abs() > 1e-3;
        if moved {
            self.0.store(level.to_bits(), Ordering::Relaxed);
        }
        moved
    }
}

/// What a drag started from: the pointer's height and the gain's control position.
#[derive(Debug, Clone, Copy)]
struct Drag {
    y: f32,
    value: f64,
}

/// The egui app: a fader for the gain beside the meter.
struct GainApp {
    editor: EditorHandle,
    meter: Arc<Meter>,
    drag: Option<Drag>,
    /// Reload was pressed for the fault shown.
    reload_asked: bool,
}

impl egui_baseview::App for GainApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut Frame) {
        let full = ui.max_rect();
        let inner_height = (full.height() - 2.0 * MARGIN).max(0.0);
        let fader = Rect::from_min_size(
            full.min + vec2(MARGIN, MARGIN),
            vec2((full.width() * 0.6 - 1.5 * MARGIN).max(0.0), inner_height),
        );
        let meter = Rect::from_min_size(
            pos2(fader.max.x + MARGIN, full.min.y + MARGIN),
            vec2(
                (full.width() - fader.width() - 3.0 * MARGIN).max(0.0),
                inner_height,
            ),
        );

        let response = ui.interact(fader, ui.scope_id().with("gain"), Sense::click_and_drag());
        self.edit(ui, &response, fader.height());

        let gain = self.editor.param_normalized(param_index::GAIN);
        let text = self
            .editor
            .format_param(param_index::GAIN, self.editor.param(param_index::GAIN));
        let painter = ui.painter();
        painter.rect_filled(full, 0.0, BACKGROUND);
        painter.rect_filled(fader, 0.0, TRACK);
        painter.rect_filled(filled(fader, gain as f32), 0.0, FADER);
        painter.rect_filled(meter, 0.0, TRACK);
        painter.rect_filled(filled(meter, self.meter.get()), 0.0, METER);
        painter.text(
            fader.center_top() + vec2(0.0, 8.0),
            Align2::CENTER_TOP,
            text,
            FontId::proportional(14.0),
            TEXT,
        );
        match self.editor.fault() {
            Some(fault) => self.fault_banner(ui, full, &fault),
            None => self.reload_asked = false,
        }
    }
}

impl GainApp {
    /// A drag on the fader is one gesture; a double-click resets the gain (a gesture of its
    /// own); a right-click asks for the host's menu for the gain (automation, MIDI learn),
    /// which the GUI thread opens.
    fn edit(&mut self, ui: &egui::Ui, response: &egui::Response, travel: f32) {
        if response.drag_started()
            && let Some(origin) = ui.input(|input| input.pointer.press_origin())
        {
            self.drag = Some(Drag {
                y: origin.y,
                value: self.editor.param_normalized(param_index::GAIN),
            });
            self.editor.begin_edit(param_index::GAIN);
        }
        if let (Some(drag), Some(pointer)) = (self.drag, response.interact_pointer_pos())
            && response.dragged()
        {
            let moved = f64::from((drag.y - pointer.y) / travel.max(1.0));
            self.editor
                .set_param_normalized(param_index::GAIN, (drag.value + moved).clamp(0.0, 1.0));
        }
        if response.drag_stopped() {
            self.end_drag();
        }
        if response.double_clicked() {
            self.editor.reset_param(param_index::GAIN);
        }
        // egui's points are the editor's logical pixels, from its top left.
        if response.secondary_clicked()
            && let Some(at) = response.interact_pointer_pos()
        {
            self.editor
                .request_param_menu(param_index::GAIN, f64::from(at.x), f64::from(at.y));
        }
    }

    /// The processor stopped: Nova outputs silence until the host restarts the plugin,
    /// which Reload asks for. Debug builds show the panic's text.
    fn fault_banner(&mut self, ui: &egui::Ui, full: Rect, fault: &ProcessingFault) {
        egui::Area::new(ui.scope_id().with("fault"))
            .fixed_pos(full.min)
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(BANNER)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width((full.width() - 16.0).max(0.0));
                        ui.colored_label(
                            TEXT,
                            "Stopped processing after an internal error; audio muted.",
                        );
                        if let Some(message) = &fault.message {
                            ui.colored_label(TEXT, egui::RichText::new(message).monospace());
                        }
                        if self.reload_asked {
                            ui.colored_label(
                                TEXT,
                                "Asked the host to restart the plugin. If audio stays muted, \
                                 reopen the session or add the plugin again.",
                            );
                        }
                        if ui.button("Reload").clicked() {
                            self.reload_asked = true;
                            self.editor.request_reload();
                        }
                    });
            });
    }

    fn end_drag(&mut self) {
        if self.drag.take().is_some() {
            self.editor.end_edit(param_index::GAIN);
        }
    }
}

impl Drop for GainApp {
    /// A window closed mid-drag still ends its gesture.
    fn drop(&mut self) {
        self.end_drag();
    }
}

/// The part of `rect` filled from the bottom up to `amount` (0..1).
fn filled(rect: Rect, amount: f32) -> Rect {
    Rect::from_min_max(
        pos2(rect.min.x, rect.max.y - rect.height() * amount),
        rect.max,
    )
}
