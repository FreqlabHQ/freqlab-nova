//! One plugin, checked step by step on the main thread of a child process.

use nova_graph::{Event, EventBuffer, EventKind, Node, NodeLayout, NoteTarget};
use nova_plugin_host::au::{AuDescription, AuInstance, AuProcessor};
use nova_plugin_host::vst3::{Vst3Instance, Vst3Processor};
use nova_plugin_host::{
    ClapInstance, ClapProcessor, GuiApi, HostInfo, HostedPlugin, ParamInfo, PluginDescription,
    PluginFormat, create_instance,
};
use serde_json::{Value, json};
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::shared::{BLOCK, PROCESS_SECONDS, SAMPLE_RATE, STEPS};

struct Recorder {
    file: std::fs::File,
}

enum Outcome {
    Pass(String),
    Warn(String),
    Skip(String),
    Fail(String),
}

impl Recorder {
    fn line(&mut self, value: Value) {
        // Flushed per line: the parent reads it even if the plugin kills this process.
        let _ = writeln!(self.file, "{value}");
        let _ = self.file.sync_data();
    }

    /// Runs one step, timing it; a Rust panic counts as a failure of the step.
    fn step<T>(&mut self, name: &str, f: impl FnOnce() -> (Outcome, Option<T>)) -> Option<T> {
        self.line(json!({ "begin": name }));
        eprintln!("[zoo] begin {name}");
        let started = Instant::now();
        let (outcome, value) = catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|panic| {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                .unwrap_or_else(|| "a panic".into());
            (Outcome::Fail(format!("panicked: {message}")), None)
        });
        let ms = started.elapsed().as_millis() as u64;
        let (status, detail) = match outcome {
            Outcome::Pass(d) => ("pass", d),
            Outcome::Warn(d) => ("warn", d),
            Outcome::Skip(d) => ("skip", d),
            Outcome::Fail(d) => ("fail", d),
        };
        eprintln!("[zoo] {name}: {status} ({ms} ms) {detail}");
        self.line(json!({ "step": name, "status": status, "ms": ms, "detail": detail }));
        value
    }

    fn not_run(&mut self, steps: &[&str], why: &str) {
        for step in steps {
            self.line(json!({ "step": step, "status": "not run", "detail": why }));
        }
    }
}

enum Plugin {
    Clap(ClapInstance),
    Vst3(Vst3Instance),
    Au(AuInstance),
}

impl Plugin {
    fn hosted(&mut self) -> &mut dyn HostedPlugin {
        match self {
            Plugin::Clap(p) => p,
            Plugin::Vst3(p) => p,
            Plugin::Au(p) => p,
        }
    }
}

enum Processor {
    Clap(ClapProcessor),
    Vst3(Vst3Processor),
    Au(AuProcessor),
}

impl Processor {
    fn layout(&self) -> NodeLayout {
        match self {
            Processor::Clap(p) => p.layout(),
            Processor::Vst3(p) => p.layout(),
            Processor::Au(p) => p.layout(),
        }
    }

    fn process(
        &mut self,
        frames: usize,
        inputs: &[Vec<f32>],
        outputs: &mut [Vec<f32>],
        events: (&EventBuffer, &mut EventBuffer),
    ) {
        match self {
            Processor::Clap(p) => {
                p.process_block(frames, inputs, outputs, events, None);
            }
            Processor::Vst3(p) => p.process_block(frames, inputs, outputs, events, None),
            Processor::Au(p) => p.process_block(frames, inputs, outputs, events, None),
        }
    }
}

#[derive(Default, Clone, Debug)]
struct AudioStats {
    blocks: u64,
    non_finite: u64,
    first_bad_block: Option<u64>,
    peak: f32,
}

/// The audio thread: `PROCESS_SECONDS` of noise and notes as fast as it goes (reported
/// on `first`), then real-time paced blocks until `stop`, as a host keeps processing
/// while the user edits state or opens the editor.
fn audio_thread(
    mut processor: Processor,
    stop: Arc<AtomicBool>,
    first: mpsc::Sender<AudioStats>,
) -> (Processor, AudioStats) {
    let layout = processor.layout();
    let inputs_n = layout.audio_inputs as usize;
    let outputs_n = layout.audio_outputs as usize;
    let mut inputs = vec![vec![0.0f32; BLOCK]; inputs_n];
    let mut outputs = vec![vec![0.0f32; BLOCK]; outputs_n];
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut seed = 0x1234_5678u32;
    let period = (SAMPLE_RATE * 0.5) as u64;
    let held = (period as f64 * 0.8) as u64;
    let chords: [[i16; 3]; 4] = [[60, 64, 67], [57, 60, 64], [53, 57, 60], [55, 59, 62]];
    let mut position = 0u64;
    let mut stats = AudioStats::default();
    let fast_blocks = (PROCESS_SECONDS * SAMPLE_RATE / BLOCK as f64) as u64;
    let mut reported = false;
    let block_time = Duration::from_secs_f64(BLOCK as f64 / SAMPLE_RATE);
    loop {
        if reported && stop.load(Ordering::Acquire) {
            break;
        }
        for channel in &mut inputs {
            for sample in channel.iter_mut() {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                *sample = (seed as f32 / u32::MAX as f32 - 0.5) * 0.5;
            }
        }
        events_in.clear();
        events_out.clear();
        for offset in 0..BLOCK as u64 {
            let t = position + offset;
            let chord = chords[((t / period) % 4) as usize];
            let kind = |key, on| {
                let note = NoteTarget::key(key);
                if on {
                    EventKind::NoteOn {
                        note,
                        velocity: 0.8,
                    }
                } else {
                    EventKind::NoteOff {
                        note,
                        velocity: 0.0,
                    }
                }
            };
            let phase = t % period;
            if phase == 0 || phase == held {
                for key in chord {
                    events_in.push(Event {
                        time: offset as u32,
                        kind: kind(key, phase == 0),
                    });
                }
            }
        }
        for channel in &mut outputs {
            channel.fill(0.0);
        }
        processor.process(BLOCK, &inputs, &mut outputs, (&events_in, &mut events_out));
        position += BLOCK as u64;
        stats.blocks += 1;
        for channel in &outputs {
            for sample in channel {
                if sample.is_finite() {
                    stats.peak = stats.peak.max(sample.abs());
                } else {
                    stats.non_finite += 1;
                    stats.first_bad_block.get_or_insert(stats.blocks);
                }
            }
        }
        if !reported && stats.blocks >= fast_blocks {
            let _ = first.send(stats.clone());
            stats = AudioStats::default();
            reported = true;
        }
        if reported {
            std::thread::sleep(block_time);
        }
    }
    (processor, stats)
}

fn pump(seconds: f64) {
    use objc2_foundation::{NSDate, NSRunLoop};
    let until = NSDate::dateWithTimeIntervalSinceNow(seconds);
    NSRunLoop::currentRunLoop().runUntilDate(&until);
}

/// Runs the main thread for a while as a host's event loop and timer would.
fn settle(plugin: &mut Plugin, seconds: f64) {
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < until {
        pump(0.01);
        let _ = plugin.hosted().poll();
    }
}

fn db(peak: f32) -> String {
    if peak > 0.0 {
        format!("{:.1} dBFS", 20.0 * peak.log10())
    } else {
        "silent".into()
    }
}

/// The parameter a state round trip changes: one the user could set, continuous if
/// possible (stepped and list parameters can mean "load a program").
fn pick_param(params: &[ParamInfo]) -> Option<ParamInfo> {
    let usable = |p: &&ParamInfo| {
        !p.is_read_only() && !p.is_hidden() && !p.is_bypass() && p.max > p.min && p.is_automatable()
    };
    params
        .iter()
        .filter(usable)
        .find(|p| !p.is_stepped() && !p.is_enum())
        .or_else(|| params.iter().find(usable))
        .cloned()
}

/// Waits up to two seconds for a parameter to read `expected` (some plugins apply
/// state on their audio thread or a timer), returning the last value read and how long
/// it took.
fn wait_for(plugin: &mut Plugin, param: &ParamInfo, expected: f64) -> (f64, u64) {
    let started = Instant::now();
    loop {
        let value = plugin.hosted().param_value(param.id).unwrap_or(f64::NAN);
        if close(value, expected, param) || started.elapsed() > Duration::from_secs(2) {
            return (value, started.elapsed().as_millis() as u64);
        }
        pump(0.01);
        let _ = plugin.hosted().poll();
    }
}

fn close(a: f64, b: f64, param: &ParamInfo) -> bool {
    (a - b).abs() <= (param.max - param.min) * 2e-3 + 1e-6
}

pub(crate) fn check_one(args: &[String]) -> i32 {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSBackingStoreType, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use raw_window_handle::{AppKitWindowHandle, RawWindowHandle};

    let [description_file, steps_file, rest @ ..] = args else {
        eprintln!("usage: plugin_zoo --check-one <description.json> <steps.jsonl> [preset]");
        return 2;
    };
    let description: PluginDescription = match std::fs::read(description_file)
        .map_err(|e| e.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
    {
        Ok(description) => description,
        Err(error) => {
            eprintln!("{description_file}: {error}");
            return 2;
        }
    };
    let mut rec = match std::fs::File::create(steps_file) {
        Ok(file) => Recorder { file },
        Err(error) => {
            eprintln!("{steps_file}: {error}");
            return 2;
        }
    };

    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("not on the main thread");
        return 2;
    };
    let _app = NSApplication::sharedApplication(mtm);
    // Far off any screen and never ordered front, so nothing appears.
    let frame = NSRect::new(
        NSPoint::new(-30_000.0, -30_000.0),
        NSSize::new(1600.0, 1200.0),
    );
    // SAFETY: plain AppKit window creation on the main thread.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            frame,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: the window is owned by this `Retained`, which outlives every use of it.
    unsafe { window.setReleasedWhenClosed(false) };
    let Some(view) = window.contentView() else {
        eprintln!("the window has no content view");
        return 2;
    };
    let handle = RawWindowHandle::AppKit(AppKitWindowHandle::new(
        std::ptr::NonNull::from(&*view).cast(),
    ));
    let host = HostInfo {
        name: "Nova Plugin Zoo".into(),
        ..HostInfo::default()
    };

    let plugin = rec.step("load", || {
        // The format-independent path first, then the concrete instance the remaining
        // steps need (HostedPlugin has no editor calls).
        let generic = match create_instance(&description, &host) {
            Ok(generic) => generic,
            Err(error) => return (Outcome::Fail(format!("create_instance: {error}")), None),
        };
        let generic_name = generic.name();
        drop(generic);
        let loaded = match description.format {
            PluginFormat::Clap => {
                ClapInstance::load(&description.path, &description.id, &host).map(Plugin::Clap)
            }
            PluginFormat::Vst3 => {
                Vst3Instance::load(&description.path, Some(&description.id)).map(Plugin::Vst3)
            }
            PluginFormat::Au => match AuDescription::from_id(&description.id) {
                Some(au) => AuInstance::from_bundle(&description.path, Some(au)).map(Plugin::Au),
                None => {
                    return (Outcome::Fail(format!("bad AU id {}", description.id)), None);
                }
            },
            // The zoo's later steps are editor and format calls LV2 has no zoo case for.
            PluginFormat::Lv2 => {
                return (Outcome::Skip(format!("{generic_name}: LV2")), None);
            }
        };
        match loaded {
            Ok(plugin) => (
                Outcome::Pass(format!(
                    "create_instance made {generic_name:?}, then a second instance"
                )),
                Some(plugin),
            ),
            Err(error) => (Outcome::Fail(format!("second instance: {error}")), None),
        }
    });
    let Some(mut plugin) = plugin else {
        rec.not_run(&STEPS[1..STEPS.len() - 1], "load failed");
        return 0;
    };

    let params = rec
        .step("params", || {
            let params = plugin.hosted().params();
            let mut bad = Vec::new();
            for p in &params {
                let value = plugin.hosted().param_value(p.id);
                let ok = value.is_some_and(|v| v.is_finite());
                if !ok {
                    bad.push(format!("{} ({}) = {value:?}", p.name, p.id));
                }
                // Text for every parameter, as a generic editor shows it.
                let _ = value.map(|v| plugin.hosted().param_to_text(p.id, v));
            }
            let first = params.first().map_or(String::new(), |p| {
                let value = plugin.hosted().param_value(p.id).unwrap_or(f64::NAN);
                let text = plugin
                    .hosted()
                    .param_to_text(p.id, value)
                    .unwrap_or_default();
                format!(", first {:?} = {value} ({text:?})", p.name)
            });
            let outcome = if bad.is_empty() {
                Outcome::Pass(format!("{} params{first}", params.len()))
            } else {
                Outcome::Fail(format!(
                    "{} params, unreadable values: {}",
                    params.len(),
                    bad.join(", ")
                ))
            };
            (outcome, Some(params))
        })
        .unwrap_or_default();

    let processor = rec.step("activate", || {
        let activated = match &mut plugin {
            Plugin::Clap(p) => p
                .activate(SAMPLE_RATE, 1, BLOCK as u32)
                .map(Processor::Clap),
            Plugin::Vst3(p) => p.activate(SAMPLE_RATE, BLOCK as u32).map(Processor::Vst3),
            Plugin::Au(p) => p.activate(SAMPLE_RATE, BLOCK as u32).map(Processor::Au),
        };
        match activated {
            Ok(processor) => {
                let layout = processor.layout();
                (
                    Outcome::Pass(format!(
                        "{} Hz, {BLOCK} frames, {} in / {} out channels",
                        SAMPLE_RATE, layout.audio_inputs, layout.audio_outputs
                    )),
                    Some(processor),
                )
            }
            Err(error) => (Outcome::Fail(error.to_string()), None),
        }
    });

    let stop = Arc::new(AtomicBool::new(false));
    let audio = match processor {
        Some(processor) => {
            let layout = processor.layout();
            let (sender, receiver) = mpsc::channel();
            let flag = stop.clone();
            let spawned = std::thread::Builder::new()
                .name("zoo-audio".into())
                .spawn(move || audio_thread(processor, flag, sender));
            match spawned {
                Ok(thread) => Some((layout, receiver, thread)),
                Err(error) => {
                    eprintln!("couldn't start the audio thread: {error}");
                    return 2;
                }
            }
        }
        None => None,
    };
    let instrument = description.is_instrument();

    let mut audio_alive = false;
    if let Some((layout, receiver, _)) = &audio {
        rec.step::<()>("process", || {
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                match receiver.recv_timeout(Duration::from_millis(10)) {
                    Ok(stats) => {
                        audio_alive = true;
                        let what = format!(
                            "{} blocks of {}{}, peak {}",
                            stats.blocks,
                            if layout.audio_inputs > 0 {
                                "noise"
                            } else {
                                "silence"
                            },
                            " and chords",
                            db(stats.peak)
                        );
                        let outcome = if stats.non_finite > 0 {
                            Outcome::Fail(format!(
                                "{} non-finite samples, first in block {:?}; {what}",
                                stats.non_finite, stats.first_bad_block
                            ))
                        } else if layout.audio_outputs == 0 {
                            Outcome::Warn(format!("no audio outputs; {what}"))
                        } else if stats.peak == 0.0 {
                            Outcome::Warn(format!(
                                "silent output {}; {what}",
                                if instrument {
                                    "from an instrument given notes"
                                } else {
                                    "from an effect given noise"
                                }
                            ))
                        } else {
                            Outcome::Pass(what)
                        };
                        return (outcome, None);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {
                        pump(0.0);
                        let _ = plugin.hosted().poll();
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        return (
                            Outcome::Fail(
                                "the audio thread didn't finish 3 s of audio in 60 s".into(),
                            ),
                            None,
                        );
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return (
                            Outcome::Fail("the audio thread ended (panicked)".into()),
                            None,
                        );
                    }
                }
            }
        });
    } else {
        rec.not_run(&["process"], "not activated");
    }
    if audio.is_some() && !audio_alive {
        // A hung audio thread can't be taken back; leave the rest to the parent's record.
        rec.not_run(
            &["state", "preset", "editor", "deactivate", "drop"],
            "the audio thread is stuck",
        );
        return 0;
    }

    rec.step::<()>("state", || {
        let Some(param) = pick_param(&params) else {
            return (Outcome::Skip("no writable parameter to change".into()), None);
        };
        let original = match plugin.hosted().param_value(param.id) {
            Some(v) => v,
            None => return (Outcome::Fail(format!("no value for {:?}", param.name)), None),
        };
        // An end of the range: every plugin represents it exactly, so a quantising
        // parameter can't make a correct round trip look wrong.
        let target = if close(original, param.max, &param) {
            param.min
        } else {
            param.max
        };
        let fail = |what: String| (Outcome::Fail(what), None);
        let s0 = match plugin.hosted().save_state() {
            Ok(s) => s,
            Err(e) => return fail(format!("save: {e}")),
        };
        // Kept for inspection, and as the starting point for a preset (see --presets).
        let _ = std::fs::write(Path::new(steps_file).with_extension("").with_extension("state"), &s0);
        if let Err(e) = plugin.hosted().set_param(param.id, target) {
            return fail(format!("set {:?} to {target}: {e}", param.name));
        }
        let (after_set, set_ms) = wait_for(&mut plugin, &param, target);
        // A VST3 controller shows the value at once, but the component (whose state is
        // saved) only hears of it in its next blocks.
        settle(&mut plugin, 0.3);
        let mut notes = Vec::new();
        if !close(after_set, target, &param) {
            notes.push(format!("note: set {:?} to {target}, reads {after_set}", param.name));
        }
        let s1 = match plugin.hosted().save_state() {
            Ok(s) => s,
            Err(e) => return fail(format!("second save: {e}")),
        };
        if let Err(e) = plugin.hosted().load_state(&s0) {
            return fail(format!("load of the first state ({} bytes): {e}", s0.len()));
        }
        let (restored, restore_ms) = wait_for(&mut plugin, &param, original);
        if let Err(e) = plugin.hosted().load_state(&s1) {
            return fail(format!("load of the changed state ({} bytes): {e}", s1.len()));
        }
        let (reapplied, reapply_ms) = wait_for(&mut plugin, &param, after_set);
        let s2 = match plugin.hosted().save_state() {
            Ok(s) => s,
            Err(e) => return fail(format!("third save: {e}")),
        };
        let summary = format!(
            "{:?} (id {}) {original} -> {after_set} ({set_ms} ms); load(first) -> {restored} ({restore_ms} ms); load(changed) -> {reapplied} ({reapply_ms} ms); states {} / {} / {} bytes, re-save {}",
            param.name,
            param.id,
            s0.len(),
            s1.len(),
            s2.len(),
            if s2 == s1 { "identical" } else { "differs" }
        );
        if s2 != s1 {
            notes.push("note: re-saving the loaded state gave different bytes".into());
        }
        let notes = if notes.is_empty() { String::new() } else { format!("; {}", notes.join("; ")) };
        let outcome = if !close(restored, original, &param) || !close(reapplied, after_set, &param) {
            Outcome::Fail(format!("state didn't restore the parameter: {summary}{notes}"))
        } else if notes.is_empty() {
            Outcome::Pass(summary)
        } else {
            Outcome::Warn(format!("{summary}{notes}"))
        };
        (outcome, None)
    });

    match rest.first() {
        None => rec.line(json!({"step": "preset", "status": "skip", "detail": "no preset given"})),
        Some(file) => {
            rec.step::<()>("preset", || {
                let bytes = match std::fs::read(file) {
                    Ok(bytes) => bytes,
                    Err(e) => return (Outcome::Fail(format!("{file}: {e}")), None),
                };
                if let Err(e) = plugin.hosted().load_state(&bytes) {
                    return (
                        Outcome::Fail(format!("load_state of {} bytes: {e}", bytes.len())),
                        None,
                    );
                }
                // A host plugin loads its children here; give it time to, while audio runs.
                settle(&mut plugin, 3.0);
                match plugin.hosted().save_state() {
                    Ok(saved) => {
                        let _ = std::fs::write(
                            Path::new(steps_file)
                                .with_extension("")
                                .with_extension("preset-saved.state"),
                            &saved,
                        );
                        (
                            Outcome::Pass(format!(
                                "loaded {} bytes from {file}, saved back {} bytes",
                                bytes.len(),
                                saved.len()
                            )),
                            None,
                        )
                    }
                    Err(e) => (
                        Outcome::Fail(format!("save after loading the preset: {e}")),
                        None,
                    ),
                }
            });
        }
    }

    rec.step::<()>("editor", || {
        let before = view.subviews().count();
        let inside = |view: &objc2_app_kit::NSView| view.subviews().count() > before;
        let result: Result<String, String> = match &mut plugin {
            Plugin::Clap(p) => {
                if !p.has_gui() {
                    return (Outcome::Skip("no clap.gui".into()), None);
                }
                if !p.is_gui_api_supported(GuiApi::Cocoa, false) {
                    return (Outcome::Skip(format!("no embedded Cocoa editor (prefers {:?})", p.preferred_gui_api())), None);
                }
                (|| {
                    p.create_gui(GuiApi::Cocoa, false).map_err(|e| format!("gui.create: {e}"))?;
                    p.set_gui_parent(handle).map_err(|e| format!("gui.set_parent: {e}"))?;
                    let size = p.gui_size();
                    // Some plugins return false from show and hide for embedded editors
                    // (the CLAP spec calls them floating-window calls in effect); the
                    // editor is up either way.
                    let show_note = match p.show_gui() {
                        Ok(()) => String::new(),
                        Err(e) => format!("; note: gui.show: {e}"),
                    };
                    for _ in 0..40 {
                        pump(0.025);
                        let _ = p.poll();
                    }
                    let embedded = inside(&view);
                    // clap-helpers' default guiHide returns false and many wrappers
                    // never override it; hosts go on to destroy regardless.
                    let hide_note = match p.hide_gui() {
                        Ok(()) => String::new(),
                        Err(e) => format!("; note: gui.hide: {e}"),
                    };
                    p.destroy_gui();
                    pump(0.2);
                    let left = view.subviews().count();
                    match (size, embedded, left == before) {
                        (Some((w, h)), true, true) if w > 0 && h > 0 => Ok(format!("{w} x {h}, embedded, removed on destroy{show_note}{hide_note}")),
                        _ => Err(format!("size {size:?}, view inside the parent: {embedded}, views left after destroy: {}", left - before.min(left))),
                    }
                })()
            }
            Plugin::Vst3(p) => {
                if !p.has_gui() {
                    return (Outcome::Skip("no NSView IPlugView".into()), None);
                }
                (|| {
                    let (w, h) = p.create_gui(handle).map_err(|e| e.to_string())?;
                    for _ in 0..40 {
                        pump(0.025);
                        let _ = p.poll();
                    }
                    let embedded = inside(&view);
                    let size = p.gui_size();
                    p.destroy_gui();
                    pump(0.2);
                    let left = view.subviews().count();
                    if w > 0 && h > 0 && embedded && left == before {
                        Ok(format!("{w} x {h} (now {size:?}), embedded, removed on close"))
                    } else {
                        Err(format!("{w} x {h}, view inside the parent: {embedded}, views left after close: {}", left - before.min(left)))
                    }
                })()
            }
            Plugin::Au(p) => {
                if !p.has_gui() {
                    return (Outcome::Skip("no kAudioUnitProperty_CocoaUI".into()), None);
                }
                match p.create_gui(handle) {
                    Ok(editor) => {
                        for _ in 0..40 {
                            pump(0.025);
                            let _ = p.poll();
                        }
                        let embedded = inside(&view);
                        let (w, h) = editor.size();
                        drop(editor);
                        pump(0.2);
                        let left = view.subviews().count();
                        if w > 0.0 && h > 0.0 && embedded && left == before {
                            Ok(format!("{w} x {h}, embedded, removed on drop"))
                        } else {
                            Err(format!("{w} x {h}, view inside the parent: {embedded}, views left after drop: {}", left - before.min(left)))
                        }
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
        };
        match result {
            Ok(detail) if detail.contains("note:") => (Outcome::Warn(detail), None),
            Ok(detail) => (Outcome::Pass(detail), None),
            Err(detail) => (Outcome::Fail(detail), None),
        }
    });

    if let Some((_, _, thread)) = audio {
        rec.step::<()>("deactivate", || {
            stop.store(true, Ordering::Release);
            let (processor, stats) = match thread.join() {
                Ok(back) => back,
                Err(_) => {
                    return (
                        Outcome::Fail("the audio thread panicked while idling".into()),
                        None,
                    );
                }
            };
            let idle = format!(
                "{} more real-time blocks while the main thread worked, peak {}",
                stats.blocks,
                db(stats.peak)
            );
            let deactivated = match (&mut plugin, processor) {
                (Plugin::Clap(p), Processor::Clap(processor)) => p.deactivate(processor),
                (Plugin::Vst3(p), Processor::Vst3(processor)) => p.deactivate(processor),
                (Plugin::Au(p), Processor::Au(processor)) => p.deactivate(processor),
                _ => unreachable!("the processor came from this plugin"),
            };
            let outcome = match deactivated {
                Err(e) => Outcome::Fail(e.to_string()),
                Ok(()) if plugin.hosted().is_active() => {
                    Outcome::Fail("still active after deactivate".into())
                }
                Ok(()) if stats.non_finite > 0 => Outcome::Fail(format!(
                    "{} non-finite samples while idling; {idle}",
                    stats.non_finite
                )),
                Ok(()) => Outcome::Pass(idle),
            };
            (outcome, None)
        });
    } else {
        rec.not_run(&["deactivate"], "not activated");
    }

    rec.step::<()>("drop", || {
        drop(plugin);
        pump(0.2);
        (Outcome::Pass(String::new()), None)
    });
    window.close();
    0
}
