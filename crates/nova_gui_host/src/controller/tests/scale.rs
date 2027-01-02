//! The system's scale for hosts that send none (`quirks::editor_scale`).

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::quirks::window_scale::WindowScale;
use nova_host_context::{HostFamily, LoadedFormat};

/// The system's scale the test sets: the window's, and its monitor's.
#[derive(Clone)]
struct System(Arc<(AtomicU64, AtomicU64)>);

impl System {
    fn at(window: f64, monitor: f64) -> Self {
        Self(Arc::new((
            AtomicU64::new(window.to_bits()),
            AtomicU64::new(monitor.to_bits()),
        )))
    }

    fn set(&self, scale: f64) {
        self.0.0.store(scale.to_bits(), Ordering::Relaxed);
        self.0.1.store(scale.to_bits(), Ordering::Relaxed);
    }

    /// Reads like Windows: nothing before the host gives a parent.
    fn reader(&self) -> Arc<crate::quirks::window_scale::Reader> {
        let system = self.clone();
        Arc::new(move |parent| {
            parent?;
            Some(WindowScale {
                window: f64::from_bits(system.0.0.load(Ordering::Relaxed)),
                monitor: f64::from_bits(system.0.1.load(Ordering::Relaxed)),
            })
        })
    }
}

/// A host counting physical pixels: records the sizes it is asked for, and answers with
/// `set_size` on the controller when it has one.
#[derive(Default)]
struct PixelHost {
    requests: Mutex<Vec<GuiSize>>,
    controller: Mutex<Option<std::sync::Weak<GuiController>>>,
}

impl HostGui for PixelHost {
    fn size_unit(&self) -> GuiSizeUnit {
        GuiSizeUnit::PhysicalPixels
    }

    fn request_resize(&self, size: GuiSize) -> PluginResult<()> {
        self.requests.lock().push(size);
        let controller = self.controller.lock().clone();
        if let Some(controller) = controller.and_then(|weak| weak.upgrade()) {
            // A host that runs the plugin's run loop from inside the call would have the
            // watch look again now.
            let generation = controller.runtime.lock().generation;
            controller.system_scale.follow(generation);
            controller.set_size(size)?;
        }
        Ok(())
    }
}

/// An editor recording each scale it is given.
#[derive(Clone, Default)]
struct Scales(Arc<Mutex<Vec<f64>>>);

impl GuiFactory for Scales {
    fn create_gui_runtime(
        &self,
        _run_loop: &novonotes_run_loop::RunLoopLocal,
        _request: crate::GuiRuntimeRequest,
    ) -> PluginResult<Box<dyn crate::GuiRuntime>> {
        Ok(Box::new(self.clone()))
    }
}

impl crate::GuiRuntime for Scales {
    fn set_scale(&mut self, scale: f64) -> PluginResult<()> {
        self.0.lock().push(scale);
        Ok(())
    }

    fn set_size(&mut self, _size: GuiSize) -> PluginResult<()> {
        Ok(())
    }
}

fn controller_in(
    family: HostFamily,
    format: LoadedFormat,
    system: &System,
    host: Arc<PixelHost>,
    editor: Scales,
) -> Arc<GuiController> {
    let controller = Arc::new(GuiController::with_system_scale(
        editor,
        free_handle(),
        context_for(family, format),
        host.clone(),
        system.reader(),
        false,
    ));
    *host.controller.lock() = Some(Arc::downgrade(&controller));
    controller
}

fn size(width: u32, height: u32) -> GuiSize {
    GuiSize { width, height }
}

#[test]
fn a_host_that_sends_no_scale_gets_the_windows_and_hears_the_new_size() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let host = Arc::new(PixelHost::default());
    let editor = Scales::default();
    let controller = controller_in(
        HostFamily::AbletonLive,
        LoadedFormat::Vst3,
        &System::at(1.5, 1.5),
        host.clone(),
        editor.clone(),
    );
    controller.create(embedded()).unwrap();
    assert_eq!(
        controller.get_size().unwrap(),
        size(600, 400),
        "no parent yet"
    );

    controller.set_parent(host_window()).unwrap();
    assert_eq!(controller.get_size().unwrap(), size(900, 600));
    assert!(
        host.requests.lock().is_empty(),
        "not from inside set_parent"
    );
    turn(guard.local());

    assert_eq!(*host.requests.lock(), [size(900, 600)]);
    assert_eq!(
        *editor.0.lock(),
        [1.5],
        "the editor opened at the window's scale"
    );
    controller.destroy();
}

#[test]
fn a_scale_the_host_sends_later_replaces_the_windows() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let controller = controller_in(
        HostFamily::Unknown,
        LoadedFormat::Clap,
        &System::at(1.5, 1.5),
        Arc::new(PixelHost::default()),
        Scales::default(),
    );
    controller.create(embedded()).unwrap();
    controller.set_parent(host_window()).unwrap();
    turn(guard.local());

    controller.set_scale(2.0).unwrap();
    assert_eq!(
        controller.get_size().unwrap(),
        size(1200, 800),
        "at the host's 2, not 1.5 times 2"
    );
    let generation = controller.runtime.lock().generation;
    assert!(
        !controller.system_scale.follow(generation),
        "the window is no longer followed"
    );
    controller.destroy();
}

#[test]
fn a_host_that_sends_a_scale_first_keeps_it() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let host = Arc::new(PixelHost::default());
    let controller = controller_in(
        HostFamily::Reaper,
        LoadedFormat::Vst3,
        &System::at(1.5, 1.5),
        host.clone(),
        Scales::default(),
    );
    controller.create(embedded()).unwrap();
    controller.set_scale(1.25).unwrap();
    controller.set_parent(host_window()).unwrap();
    turn(guard.local());

    assert_eq!(controller.get_size().unwrap(), size(750, 500));
    assert!(host.requests.lock().is_empty(), "the host knows its size");
    controller.destroy();
}

#[test]
fn cubase_and_stretched_windows_take_the_windows_scale_over_the_hosts() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    for (family, system, expected) in [
        (HostFamily::SteinbergCubase, System::at(1.5, 1.5), 1.5),
        (HostFamily::Renoise, System::at(1.0, 1.5), 1.0),
    ] {
        let controller = controller_in(
            family,
            LoadedFormat::Vst3,
            &system,
            Arc::new(PixelHost::default()),
            Scales::default(),
        );
        controller.create(embedded()).unwrap();
        controller.set_scale(2.0).unwrap();
        controller.set_parent(host_window()).unwrap();
        turn(guard.local());
        assert_eq!(controller.layout.scale(), expected, "{family:?}");
        controller.destroy();
    }
}

#[test]
fn the_editor_follows_its_window_to_another_monitor_once() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let host = Arc::new(PixelHost::default());
    let editor = Scales::default();
    let system = System::at(1.0, 1.0);
    let controller = controller_in(
        HostFamily::FlStudio,
        LoadedFormat::Clap,
        &system,
        host.clone(),
        editor.clone(),
    );
    controller.create(embedded()).unwrap();
    controller.set_parent(host_window()).unwrap();
    turn(guard.local());
    assert!(host.requests.lock().is_empty(), "nothing changed at 100 %");
    let generation = controller.runtime.lock().generation;
    assert!(controller.system_scale.follow(generation), "nothing to do");

    system.set(2.0);
    assert!(controller.system_scale.follow(generation));

    assert_eq!(controller.get_size().unwrap(), size(1200, 800));
    assert_eq!(
        *host.requests.lock(),
        [size(1200, 800)],
        "asked once, though the host's call looked again"
    );
    assert_eq!(*editor.0.lock(), [1.0, 2.0]);
    controller.destroy();
    assert!(
        !controller.system_scale.follow(generation),
        "a closed editor isn't followed"
    );
}
