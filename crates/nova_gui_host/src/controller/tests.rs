use super::resize::GuiResizePolicy;
use super::*;
use dpi::LogicalSize;
use nova_plugin_api::GuiSizeUnit;

use crate::ParentWindowHandle;

#[test]
fn clamps_a_logical_resize_request_to_logical_limits_at_any_scale() {
    let layout = HostGuiLayout::new(
        GuiSize {
            width: 600,
            height: 400,
        },
        limits((300, 200), (900, 600)),
        GuiResizePolicy::Free,
    );
    layout.set_scale(1.5);

    let clamped = layout.clamp_logical_size(LogicalSize::new(1000.0, 100.0));

    assert_eq!((clamped.width, clamped.height), (900.0, 200.0));
}

#[test]
fn physical_pixel_hosts_get_sizes_and_limits_at_their_scale() {
    // plugin.toml sizes are logical: at 150 % a Windows host sees 1.5 times as many pixels.
    let layout = HostGuiLayout::new(
        GuiSize {
            width: 640,
            height: 420,
        },
        limits((480, 340), (1280, 900)),
        GuiResizePolicy::Free,
    );
    layout.set_scale(1.5);
    assert_eq!(
        layout.accepted_size(),
        GuiSize {
            width: 960,
            height: 630
        },
        "the default size follows the scale"
    );
    assert_eq!(
        layout.clamp_size(GuiSize {
            width: 100,
            height: 5000
        }),
        GuiSize {
            width: 720,
            height: 1350
        }
    );
    // Back to 100 %: the same logical size again.
    layout.set_scale(1.0);
    assert_eq!(
        layout.accepted_size(),
        GuiSize {
            width: 640,
            height: 420
        }
    );
}

#[test]
fn logical_point_hosts_keep_sizes_when_the_scale_changes() {
    let layout = HostGuiLayout::new(
        GuiSize {
            width: 640,
            height: 420,
        },
        limits((480, 340), (1280, 900)),
        GuiResizePolicy::Free,
    );
    layout.set_host_size_unit(GuiSizeUnit::LogicalPoints);
    layout.set_scale(2.0);
    assert_eq!(
        layout.accepted_size(),
        GuiSize {
            width: 640,
            height: 420
        }
    );
    assert_eq!(
        layout.clamp_size(GuiSize {
            width: 2000,
            height: 100
        }),
        GuiSize {
            width: 1280,
            height: 340
        }
    );
}

#[test]
fn a_fixed_editor_keeps_its_logical_size_at_any_scale() {
    let size = GuiSize {
        width: 400,
        height: 300,
    };
    let layout = HostGuiLayout::new(
        size,
        limits((400, 300), (400, 300)),
        GuiResizePolicy::Fixed(size),
    );
    layout.set_scale(2.0);
    assert_eq!(
        layout.clamp_size(GuiSize {
            width: 10,
            height: 10
        }),
        GuiSize {
            width: 800,
            height: 600
        }
    );
}

fn limits(min: (u32, u32), max: (u32, u32)) -> GuiSizeLimits {
    GuiSizeLimits {
        min: GuiSize {
            width: min.0,
            height: min.1,
        },
        max: GuiSize {
            width: max.0,
            height: max.1,
        },
    }
}

#[test]
fn aspect_lock_follows_the_edge_the_host_moved_and_reports_the_ratio() {
    let initial = GuiSize {
        width: 800,
        height: 450,
    };
    let layout = HostGuiLayout::new(
        initial,
        limits((400, 225), (1600, 900)),
        GuiResizePolicy::aspect(initial),
    );
    let hints = layout.resize_hints();
    assert!(hints.preserve_aspect_ratio);
    assert_eq!(
        (hints.aspect_ratio_width, hints.aspect_ratio_height),
        (16, 9)
    );
    // Wider: width decides.
    assert_eq!(
        layout.clamp_size(GuiSize {
            width: 1200,
            height: 460
        }),
        GuiSize {
            width: 1200,
            height: 675
        }
    );
    // Taller: height decides.
    assert_eq!(
        layout.clamp_size(GuiSize {
            width: 810,
            height: 900
        }),
        GuiSize {
            width: 1600,
            height: 900
        }
    );
    // Past the limits: the largest size at the ratio.
    assert_eq!(
        layout.clamp_size(GuiSize {
            width: 4000,
            height: 450
        }),
        GuiSize {
            width: 1600,
            height: 900
        }
    );
    assert_eq!(
        layout.clamp_size(GuiSize {
            width: 10,
            height: 450
        }),
        GuiSize {
            width: 400,
            height: 225
        }
    );
}

#[test]
fn a_fixed_editor_refuses_resizing() {
    let initial = GuiSize {
        width: 500,
        height: 300,
    };
    let layout = HostGuiLayout::new(
        initial,
        limits((100, 100), (2000, 2000)),
        GuiResizePolicy::Fixed(initial),
    );
    assert!(!layout.can_resize());
    assert!(!layout.resize_hints().can_resize_horizontally);
    assert_eq!(
        layout.clamp_size(GuiSize {
            width: 900,
            height: 900
        }),
        initial
    );
}

#[test]
fn limits_clamp_each_side() {
    let limits = GuiSizeLimits {
        min: GuiSize {
            width: 320,
            height: 240,
        },
        max: GuiSize {
            width: 640,
            height: 480,
        },
    };
    let clamped = limits.clamp(GuiSize {
        width: 100,
        height: 900,
    });

    assert_eq!(clamped.width, 320);
    assert_eq!(clamped.height, 480);
}

#[test]
fn inverted_limits_clamp_without_panicking() {
    let limits = GuiSizeLimits {
        min: GuiSize {
            width: 800,
            height: 600,
        },
        max: GuiSize {
            width: 400,
            height: 300,
        },
    };
    let clamped = limits.clamp(GuiSize {
        width: 500,
        height: 500,
    });

    assert_eq!((clamped.width, clamped.height), (400, 300));
}

/// A host's `request_resize`, as the resize quirks describe hosts: it may call the
/// controller's `set_size` during the request, and answers what it is told to.
struct ResizingHost {
    sizes_editor_to: Option<(GuiResizeHandle, GuiSize)>,
    accepts: bool,
}

impl nova_plugin_api::HostGui for ResizingHost {
    fn request_resize(&self, _size: GuiSize) -> PluginResult<()> {
        if let Some((handle, size)) = &self.sizes_editor_to {
            // What `GuiController::set_size` records for the host's call.
            handle.layout.store_accepted_size(*size);
        }
        if self.accepts {
            Ok(())
        } else {
            Err(PluginError::InvalidState)
        }
    }
}

fn free_handle() -> GuiResizeHandle {
    let handle = GuiResizeHandle::new(
        GuiSize {
            width: 600,
            height: 400,
        },
        limits((300, 200), (1200, 800)),
        true,
        false,
    );
    handle.set_host_size_unit(GuiSizeUnit::LogicalPoints);
    handle
}

#[test]
fn a_host_that_sizes_the_editor_and_then_refuses_is_believed() {
    let handle = free_handle();
    let host = ResizingHost {
        sizes_editor_to: Some((
            handle.clone(),
            GuiSize {
                width: 790,
                height: 500,
            },
        )),
        accepts: false,
    };
    let mut applied = false;
    let size = handle
        .request_resize(LogicalSize::new(800.0, 500.0), &host, |_| {
            applied = true;
            Ok(())
        })
        .expect("the host's own set_size grants the request");
    assert_eq!((size.width, size.height), (790.0, 500.0));
    assert!(!applied, "the host already sized the view");
}

#[test]
fn a_host_that_accepts_without_sizing_has_the_view_resized_for_it() {
    let handle = free_handle();
    let host = ResizingHost {
        sizes_editor_to: None,
        accepts: true,
    };
    let mut applied = None;
    let size = handle
        .request_resize(LogicalSize::new(800.0, 500.0), &host, |size| {
            applied = Some((size.width, size.height));
            Ok(())
        })
        .unwrap();
    assert_eq!(applied, Some((800.0, 500.0)));
    assert_eq!((size.width, size.height), (800.0, 500.0));
    assert_eq!(
        handle.current_size(),
        GuiSize {
            width: 800,
            height: 500
        }
    );
}

#[test]
fn a_refused_resize_keeps_the_last_accepted_size() {
    let handle = free_handle();
    let host = ResizingHost {
        sizes_editor_to: None,
        accepts: false,
    };
    let mut applied = false;
    let refused = handle.request_resize(LogicalSize::new(800.0, 500.0), &host, |_| {
        applied = true;
        Ok(())
    });
    assert!(refused.is_err());
    assert!(!applied);
    assert_eq!(
        handle.current_size(),
        GuiSize {
            width: 600,
            height: 400
        }
    );
}

struct NoEditor;

impl GuiFactory for NoEditor {
    fn create_gui_runtime(
        &self,
        _run_loop: &novonotes_run_loop::RunLoopLocal,
        _request: crate::GuiRuntimeRequest,
    ) -> PluginResult<Box<dyn crate::GuiRuntime>> {
        Err(PluginError::InvalidState)
    }
}

fn controller() -> GuiController {
    controller_reporting_to(Arc::new(TestHost::default()))
}

/// A controller whose editors never open, telling `host` so.
fn controller_reporting_to(host: Arc<TestHost>) -> GuiController {
    GuiController::new_with_resize_handle(
        NoEditor,
        free_handle(),
        context_for(
            nova_host_context::HostFamily::Unknown,
            nova_host_context::LoadedFormat::Clap,
        ),
        host,
    )
}

/// The host's window, in logical points: records what the controller tells it.
#[derive(Default)]
struct TestHost {
    /// Each `closed` call's `was_destroyed`.
    closed: Mutex<Vec<bool>>,
}

impl HostGui for TestHost {
    fn size_unit(&self) -> GuiSizeUnit {
        GuiSizeUnit::LogicalPoints
    }

    fn request_resize(&self, _size: GuiSize) -> PluginResult<()> {
        Ok(())
    }

    fn closed(&self, was_destroyed: bool) {
        self.closed.lock().push(was_destroyed);
    }
}

#[test]
fn an_editor_that_fails_to_open_is_reported_to_the_host_as_gone() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let host = Arc::new(TestHost::default());
    let controller = controller_reporting_to(host.clone());
    controller.create(embedded()).unwrap();
    controller.set_parent(host_window()).unwrap();
    assert!(host.closed.lock().is_empty(), "the editor opens later");
    turn(guard.local());
    assert_eq!(
        *host.closed.lock(),
        [true],
        "the host destroys the GUI rather than show an empty window"
    );
    controller.destroy();
}

/// Editors never open; what stands in their place is recorded instead of drawn.
#[derive(Default)]
struct NoEditorWithStandIn {
    /// Each stand-in's text.
    stand_ins: Mutex<Vec<String>>,
}

struct StandIn;

impl crate::GuiRuntime for StandIn {
    fn set_scale(&mut self, _scale: f64) -> PluginResult<()> {
        Ok(())
    }
    fn set_size(&mut self, _size: GuiSize) -> PluginResult<()> {
        Ok(())
    }
}

impl GuiFactory for NoEditorWithStandIn {
    fn create_gui_runtime(
        &self,
        _run_loop: &novonotes_run_loop::RunLoopLocal,
        _request: crate::GuiRuntimeRequest,
    ) -> PluginResult<Box<dyn crate::GuiRuntime>> {
        Err(PluginError::Message("no OpenGL 3.2 context".into()))
    }

    fn create_failure_runtime(
        &self,
        _run_loop: &novonotes_run_loop::RunLoopLocal,
        _parent: &ParentWindowHandle,
        text: &str,
    ) -> PluginResult<Box<dyn crate::GuiRuntime>> {
        self.stand_ins.lock().push(text.to_owned());
        Ok(Box::new(StandIn))
    }
}

#[test]
fn a_vst3_host_gets_a_notice_in_place_of_an_editor_that_fails_to_open() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let host = Arc::new(TestHost::default());
    let factory = Arc::new(NoEditorWithStandIn::default());
    let controller = GuiController::new_with_resize_handle(
        RecordingFactory(factory.clone()),
        free_handle(),
        context_for(
            nova_host_context::HostFamily::Unknown,
            nova_host_context::LoadedFormat::Vst3,
        ),
        host.clone(),
    );
    controller.create(embedded()).unwrap();
    controller.set_parent(host_window()).unwrap();
    turn(guard.local());
    let stand_ins = factory.stand_ins.lock().clone();
    assert_eq!(stand_ins.len(), 1, "one notice, in the editor's place");
    assert!(
        stand_ins[0].contains("no OpenGL 3.2 context") && stand_ins[0].contains("unaffected"),
        "it says why and that the audio is fine: {}",
        stand_ins[0]
    );
    assert!(
        controller
            .runtime
            .lock()
            .session
            .as_ref()
            .is_some_and(|session| session.handle.is_some()),
        "the notice is the session's editor"
    );
    assert!(
        host.closed.lock().is_empty(),
        "a VST3 host has nothing to be told"
    );
    controller.destroy();
}

/// Shares a factory with the test, which keeps a handle to read what it recorded.
struct RecordingFactory(Arc<NoEditorWithStandIn>);

impl GuiFactory for RecordingFactory {
    fn create_gui_runtime(
        &self,
        run_loop: &novonotes_run_loop::RunLoopLocal,
        request: crate::GuiRuntimeRequest,
    ) -> PluginResult<Box<dyn crate::GuiRuntime>> {
        self.0.create_gui_runtime(run_loop, request)
    }

    fn create_failure_runtime(
        &self,
        run_loop: &novonotes_run_loop::RunLoopLocal,
        parent: &ParentWindowHandle,
        text: &str,
    ) -> PluginResult<Box<dyn crate::GuiRuntime>> {
        self.0.create_failure_runtime(run_loop, parent, text)
    }
}

#[test]
fn an_editor_failing_after_its_session_closed_is_not_reported() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let host = Arc::new(TestHost::default());
    let controller = controller_reporting_to(host.clone());
    controller.create(embedded()).unwrap();
    controller.set_parent(host_window()).unwrap();
    controller.destroy();
    turn(guard.local());
    assert!(host.closed.lock().is_empty());
}

fn embedded() -> GuiConfig {
    GuiConfig {
        api: nova_format_runtime::PLATFORM_GUI_API,
        is_floating: false,
    }
}

#[test]
fn a_new_session_is_visible_until_the_host_hides_it() {
    let controller = controller();
    controller.create(embedded()).unwrap();
    let visible = || controller.runtime.lock().session.as_ref().unwrap().visible;
    assert!(
        visible(),
        "a host that never calls show still gets its editor"
    );
    controller.hide().unwrap();
    assert!(!visible());
}

#[test]
fn creating_again_replaces_the_session_and_destroy_ends_it() {
    let controller = controller();
    controller.create(embedded()).unwrap();
    let first = controller
        .runtime
        .lock()
        .session
        .as_ref()
        .unwrap()
        .generation;
    controller.create(embedded()).unwrap();
    let second = controller
        .runtime
        .lock()
        .session
        .as_ref()
        .unwrap()
        .generation;
    assert_ne!(
        first, second,
        "a posted creation for the first is now stale"
    );
    controller.destroy();
    assert!(controller.runtime.lock().session.is_none());
    assert!(controller.show().is_err());
}

#[test]
fn only_the_platform_api_is_supported_embedded_and_no_floating_by_default() {
    let controller = controller();
    assert!(controller.is_api_supported(nova_format_runtime::PLATFORM_GUI_API, false));
    assert!(!controller.is_api_supported(nova_format_runtime::PLATFORM_GUI_API, true));
    let other = if cfg!(target_os = "windows") {
        GuiApi::Cocoa
    } else {
        GuiApi::Win32
    };
    assert!(!controller.is_api_supported(other, false));
}

/// A factory and its editor in one: counts how often the open editor was given a size.
#[derive(Clone, Default)]
struct Sizes(Arc<std::sync::atomic::AtomicUsize>);

impl Sizes {
    fn count(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl GuiFactory for Sizes {
    fn create_gui_runtime(
        &self,
        _run_loop: &novonotes_run_loop::RunLoopLocal,
        _request: crate::GuiRuntimeRequest,
    ) -> PluginResult<Box<dyn crate::GuiRuntime>> {
        Ok(Box::new(self.clone()))
    }
}

impl crate::GuiRuntime for Sizes {
    fn set_scale(&mut self, _scale: f64) -> PluginResult<()> {
        Ok(())
    }

    fn set_size(&mut self, _size: GuiSize) -> PluginResult<()> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

fn host_window() -> HostWindow {
    host_window_at(0x10)
}

/// A host view at `address`, never dereferenced: the test factories make no native view.
fn host_window_at(address: u8) -> HostWindow {
    if cfg!(windows) {
        HostWindow::Win32 {
            hwnd: std::num::NonZeroIsize::new(isize::from(address)).unwrap(),
        }
    } else if cfg!(target_os = "linux") {
        HostWindow::X11 {
            window: std::num::NonZeroU64::new(u64::from(address)).unwrap(),
        }
    } else {
        HostWindow::Cocoa {
            ns_view: std::num::NonZeroUsize::new(usize::from(address)).unwrap(),
        }
    }
}

/// Runs what has been posted to the run loop so far.
fn turn(run_loop: &novonotes_run_loop::RunLoopLocal) {
    novonotes_run_loop::RunLoop::post(|run_loop| run_loop.stop()).unwrap();
    run_loop.run();
}

fn context_for(
    family: nova_host_context::HostFamily,
    format: nova_host_context::LoadedFormat,
) -> HostContext {
    let mut host = nova_host_context::detect_host_from_path("/some/unknown-host");
    host.family = family;
    HostContext::new(host, format, nova_host_context::SystemContext::detect()).0
}

/// A controller in `family`'s `format` host with its editor open, and the editor's sizes.
fn open_editor(
    family: nova_host_context::HostFamily,
    format: nova_host_context::LoadedFormat,
    run_loop: &novonotes_run_loop::RunLoopLocal,
) -> (GuiController, Sizes) {
    let sizes = Sizes::default();
    let controller = GuiController::new_with_resize_handle(
        sizes.clone(),
        free_handle(),
        context_for(family, format),
        Arc::new(TestHost::default()),
    );
    controller.create(embedded()).unwrap();
    controller.set_parent(host_window()).unwrap();
    turn(run_loop);
    assert_eq!(sizes.count(), 1, "the new editor got its size");
    (controller, sizes)
}

const RESIZED: GuiSize = GuiSize {
    width: 700,
    height: 500,
};

#[test]
fn cubase_vst3_has_each_size_applied_again_after_its_call_returns() {
    use nova_host_context::{HostFamily, LoadedFormat};
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    for (family, format, resynced) in [
        (HostFamily::SteinbergCubase, LoadedFormat::Vst3, true),
        (HostFamily::SteinbergCubase, LoadedFormat::Clap, false),
        (HostFamily::AbletonLive, LoadedFormat::Vst3, false),
    ] {
        let (controller, sizes) = open_editor(family, format, guard.local());

        controller.set_size(RESIZED).unwrap();
        assert_eq!(
            sizes.count(),
            2,
            "{family:?} {format:?}: applied in the call"
        );
        turn(guard.local());

        assert_eq!(
            sizes.count(),
            if resynced { 3 } else { 2 },
            "{family:?} {format:?}: after the host's own adjustment"
        );
        controller.destroy();
    }
}

#[test]
fn a_host_repeating_a_size_does_not_have_it_applied_again() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let (controller, sizes) = open_editor(
        nova_host_context::HostFamily::Unknown,
        nova_host_context::LoadedFormat::Clap,
        guard.local(),
    );

    controller.set_size(RESIZED).unwrap();
    controller.set_size(RESIZED).unwrap();
    controller.set_size(RESIZED).unwrap();

    assert_eq!(sizes.count(), 2);
    controller.destroy();
}

#[test]
fn an_editor_reopened_at_once_waits_out_the_factorys_quiet_period() {
    struct Quiet(Sizes);
    impl GuiFactory for Quiet {
        fn create_gui_runtime(
            &self,
            run_loop: &novonotes_run_loop::RunLoopLocal,
            request: crate::GuiRuntimeRequest,
        ) -> PluginResult<Box<dyn crate::GuiRuntime>> {
            self.0.create_gui_runtime(run_loop, request)
        }

        fn recreate_quiet_period(&self) -> std::time::Duration {
            std::time::Duration::from_millis(150)
        }
    }
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let sizes = Sizes::default();
    let controller = GuiController::new_with_resize_handle(
        Quiet(sizes.clone()),
        free_handle(),
        context_for(
            nova_host_context::HostFamily::Unknown,
            nova_host_context::LoadedFormat::Clap,
        ),
        Arc::new(TestHost::default()),
    );
    let open = || {
        controller.create(embedded()).unwrap();
        controller.set_parent(host_window()).unwrap();
        turn(guard.local());
    };
    open();
    assert_eq!(sizes.count(), 1, "the first editor opens at once");

    controller.destroy();
    open();
    assert_eq!(
        sizes.count(),
        1,
        "the second waits for the first's teardown"
    );

    // Run until a later timer stops the loop: `turn` posts its stop, and on Windows a timer
    // (WM_TIMER) fires only once no posted message is waiting.
    let local = guard.local();
    local
        .schedule(std::time::Duration::from_millis(500), |run_loop| {
            run_loop.stop();
        })
        .detach();
    local.run();
    assert_eq!(sizes.count(), 2, "the second opens after the quiet period");
    controller.destroy();
}

/// A factory that records the window each editor was made in.
#[derive(Clone, Default)]
struct Windows(Arc<Mutex<Vec<String>>>);

impl GuiFactory for Windows {
    fn create_gui_runtime(
        &self,
        run_loop: &novonotes_run_loop::RunLoopLocal,
        request: crate::GuiRuntimeRequest,
    ) -> PluginResult<Box<dyn crate::GuiRuntime>> {
        self.0.lock().push(format!("{:?}", request.window));
        Sizes::default().create_gui_runtime(run_loop, request)
    }
}

#[test]
fn a_parent_replaced_before_the_editor_is_made_is_the_one_the_editor_goes_in() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let windows = Windows::default();
    let controller = GuiController::new_with_resize_handle(
        windows.clone(),
        free_handle(),
        context_for(
            nova_host_context::HostFamily::Unknown,
            nova_host_context::LoadedFormat::Clap,
        ),
        Arc::new(TestHost::default()),
    );
    controller.create(embedded()).unwrap();
    controller.set_parent(host_window_at(0x10)).unwrap();
    // The host gives another parent before the posted creation has run.
    controller.set_parent(host_window_at(0x20)).unwrap();
    turn(guard.local());

    let second = crate::GuiWindow::Embedded(host_window_at(0x20).try_into().unwrap());
    assert_eq!(*windows.0.lock(), [format!("{second:?}")]);
    controller.destroy();
}

/// What a [`Keeper`]'s editors went through.
#[derive(Default)]
struct KeeperLog {
    made: usize,
    dropped: usize,
    parked: usize,
    unparked_into: Vec<String>,
    sizes: usize,
}

/// A factory whose editors park when the host closes them, and reopen unless
/// `refuses_unpark`; a quiet period that a new editor would have to wait out.
#[derive(Clone, Default)]
struct Keeper {
    log: Arc<Mutex<KeeperLog>>,
    refuses_unpark: bool,
}

struct KeptEditor(Keeper);

impl GuiFactory for Keeper {
    fn create_gui_runtime(
        &self,
        _run_loop: &novonotes_run_loop::RunLoopLocal,
        _request: crate::GuiRuntimeRequest,
    ) -> PluginResult<Box<dyn crate::GuiRuntime>> {
        self.log.lock().made += 1;
        Ok(Box::new(KeptEditor(self.clone())))
    }

    fn recreate_quiet_period(&self) -> std::time::Duration {
        std::time::Duration::from_secs(60)
    }
}

impl crate::GuiRuntime for KeptEditor {
    fn set_scale(&mut self, _scale: f64) -> PluginResult<()> {
        Ok(())
    }

    fn set_size(&mut self, _size: GuiSize) -> PluginResult<()> {
        self.0.log.lock().sizes += 1;
        Ok(())
    }

    fn park(&mut self) -> bool {
        self.0.log.lock().parked += 1;
        true
    }

    fn unpark(
        &mut self,
        _run_loop: &novonotes_run_loop::RunLoopLocal,
        window: crate::GuiWindow,
    ) -> PluginResult<()> {
        if self.0.refuses_unpark {
            return Err(PluginError::InvalidState);
        }
        self.0.log.lock().unparked_into.push(format!("{window:?}"));
        Ok(())
    }
}

impl Drop for KeptEditor {
    fn drop(&mut self) {
        self.0.log.lock().dropped += 1;
    }
}

fn keeping_controller(keeper: &Keeper) -> GuiController {
    GuiController::new_with_resize_handle(
        keeper.clone(),
        free_handle(),
        context_for(
            nova_host_context::HostFamily::Unknown,
            nova_host_context::LoadedFormat::Clap,
        ),
        Arc::new(TestHost::default()),
    )
}

fn open_in(
    controller: &GuiController,
    window: HostWindow,
    run_loop: &novonotes_run_loop::RunLoopLocal,
) {
    controller.create(embedded()).unwrap();
    controller.set_parent(window).unwrap();
    turn(run_loop);
}

#[test]
fn a_kept_editor_is_parked_on_close_and_reopens_in_the_new_parent_at_once() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let keeper = Keeper::default();
    let controller = keeping_controller(&keeper);
    open_in(&controller, host_window_at(0x10), guard.local());

    controller.destroy();
    {
        let log = keeper.log.lock();
        assert_eq!((log.parked, log.dropped), (1, 0), "parked, not dropped");
    }

    // No quiet period: nothing was torn down.
    open_in(&controller, host_window_at(0x20), guard.local());
    let log = keeper.log.lock();
    assert_eq!(log.made, 1, "the parked editor, not a new one");
    let second = crate::GuiWindow::Embedded(host_window_at(0x20).try_into().unwrap());
    assert_eq!(log.unparked_into, [format!("{second:?}")]);
    assert_eq!(log.sizes, 2, "given the session's size again");
    drop(log);
    assert!(controller.runtime.lock().parked.is_none());
}

#[test]
fn a_parked_editor_closes_with_its_plugin() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let keeper = Keeper::default();
    let controller = keeping_controller(&keeper);
    open_in(&controller, host_window(), guard.local());
    controller.destroy();
    assert_eq!(keeper.log.lock().dropped, 0);

    drop(controller);
    assert_eq!(keeper.log.lock().dropped, 1);
}

#[test]
fn a_parked_editor_that_does_not_reopen_is_replaced_by_a_new_one() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let keeper = Keeper {
        refuses_unpark: true,
        ..Keeper::default()
    };
    let controller = keeping_controller(&keeper);
    open_in(&controller, host_window(), guard.local());
    controller.destroy();

    open_in(&controller, host_window(), guard.local());
    {
        let log = keeper.log.lock();
        assert_eq!(log.dropped, 1, "the parked one went");
        assert_eq!(log.made, 1, "the new one waits out the quiet period");
    }
    assert!(controller.runtime.lock().parked.is_none());
    drop(controller);
}

#[test]
fn an_editor_that_does_not_park_is_destroyed_on_close() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let (controller, _sizes) = open_editor(
        nova_host_context::HostFamily::Unknown,
        nova_host_context::LoadedFormat::Clap,
        guard.local(),
    );
    controller.destroy();
    let state = controller.runtime.lock();
    assert!(state.parked.is_none());
    assert!(state.last_runtime_destroyed_at.is_some());
}

/// Another plugin's editor asked for on a thread that isn't the GUI thread, as a host with
/// a UI thread per window would: its `set_parent` there.
fn open_on_another_thread() -> PluginResult<()> {
    std::thread::spawn(|| {
        let controller = controller();
        controller.create(embedded())?;
        controller.set_parent(host_window_at(0x30))
    })
    .join()
    .expect("the other UI thread")
}

#[test]
fn a_parked_editor_gives_the_gui_thread_up_when_another_thread_asks_for_it() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let keeper = Keeper::default();
    let controller = keeping_controller(&keeper);
    open_in(&controller, host_window_at(0x10), guard.local());
    controller.destroy();
    assert_eq!(
        crate::runtime::gui_thread_owner(),
        Some(std::thread::current().id()),
        "the parked editor holds the GUI thread"
    );

    assert!(matches!(
        open_on_another_thread(),
        Err(PluginError::UnsupportedHostGuiThreadingModel)
    ));
    // The parked editor closes on its own thread, which is then free.
    turn(guard.local());
    assert_eq!(keeper.log.lock().dropped, 1);
    assert_eq!(crate::runtime::gui_thread_owner(), None);

    // Its plugin's next open gets a new editor, after the quiet period.
    open_in(&controller, host_window_at(0x20), guard.local());
    let log = keeper.log.lock();
    assert!(log.unparked_into.is_empty(), "nothing was reopened");
    assert_eq!(log.made, 1, "the new one waits out the quiet period");
    drop(log);
    assert!(controller.runtime.lock().parked.is_none());
}

#[test]
fn a_parked_editor_keeps_the_gui_thread_while_an_editor_is_open_there() {
    let _turn = crate::runtime::RUN_LOOP_TURN.lock();
    let guard = novonotes_run_loop::RunLoop::init().unwrap();
    let keeper = Keeper::default();
    let kept = keeping_controller(&keeper);
    open_in(&kept, host_window_at(0x10), guard.local());
    kept.destroy();
    let (open, _sizes) = open_editor(
        nova_host_context::HostFamily::Unknown,
        nova_host_context::LoadedFormat::Clap,
        guard.local(),
    );

    assert!(matches!(
        open_on_another_thread(),
        Err(PluginError::UnsupportedHostGuiThreadingModel)
    ));
    turn(guard.local());
    assert_eq!(
        keeper.log.lock().dropped,
        0,
        "the open editor holds the thread anyway"
    );

    // Still reopened at once on the GUI thread.
    open_in(&kept, host_window_at(0x20), guard.local());
    assert_eq!(keeper.log.lock().made, 1);
    drop((open, kept));
}
