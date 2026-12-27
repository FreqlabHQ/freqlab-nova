use super::*;
use crate::ParentWindowHandle;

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
