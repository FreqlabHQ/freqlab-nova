//! What the plug-in tells the host: edits outside a gesture, parameter renames and value
//! rescans, the render mode the host's notifications imply, and when the binary may go.

use std::sync::atomic::Ordering;

use nova_aax::sys::*;
use nova_plugin_api::{ParamRescanFlags, PluginRenderMode};

use crate::fake_host::Automation;
use crate::stub_plugin::CONTROL;

use super::{BYPASS, LEVEL, input, stub};

#[test]
fn the_host_may_unload_the_binary_only_once_nothing_is_alive() {
    let (plugin, instance) = stub(usize::MAX);
    assert_eq!(plugin.can_unload_now(), ACF_FALSE);
    drop(instance);
    assert_eq!(plugin.can_unload_now(), ACF_OK);
}

#[test]
fn a_value_the_plugin_sets_outside_a_gesture_is_touched_and_released() {
    let (_plugin, mut instance) = stub(usize::MAX);
    instance.state.lock().automation.clear();
    CONTROL.value_without_gesture.store(true, Ordering::Release);
    instance.process(&input(), None);
    instance.timer();
    let calls: Vec<Automation> = instance
        .state
        .lock()
        .automation
        .iter()
        .filter(|call| !matches!(call, Automation::Current(..)))
        .cloned()
        .collect();
    assert_eq!(
        calls,
        [
            Automation::Touch(LEVEL.into()),
            Automation::Request(LEVEL.into(), 0.25),
            Automation::Release(LEVEL.into()),
        ]
    );
}

#[test]
fn a_value_inside_a_gesture_is_not_touched_again() {
    let (_plugin, mut instance) = stub(usize::MAX);
    instance.state.lock().automation.clear();
    CONTROL
        .begin_gesture_with_values
        .store(2, Ordering::Release);
    instance.process(&input(), None);
    instance.timer();
    let touches = instance
        .state
        .lock()
        .automation
        .iter()
        .filter(|call| matches!(call, Automation::Touch(_) | Automation::Release(_)))
        .count();
    assert_eq!(touches, 1, "the gesture's own touch, and no release yet");
}

#[test]
fn renames_reach_the_host_as_parameter_name_notifications() {
    let (_plugin, mut instance) = stub(usize::MAX);
    let host = CONTROL.host_params.lock().unwrap().clone().unwrap();
    host.rescan(ParamRescanFlags::INFO);
    assert!(
        instance.state.lock().notifications.is_empty(),
        "before the tick"
    );
    instance.timer();
    let renamed: Vec<String> = instance
        .state
        .lock()
        .notifications
        .iter()
        .filter(|(kind, _)| *kind == AAX_eNotificationEvent_ParameterNameChanged)
        .map(|(_, id)| {
            assert_eq!(id.last(), Some(&0), "the ID is NUL-terminated");
            String::from_utf8(id[..id.len() - 1].to_vec()).unwrap()
        })
        .collect();
    assert_eq!(renamed, [LEVEL, BYPASS]);
}

#[test]
fn a_value_rescan_posts_the_plugins_values_to_the_host() {
    let (_plugin, mut instance) = stub(usize::MAX);
    // The host sets Level, but the stub's own value stays 0.5, as after a preset change
    // the host hasn't heard of.
    instance.automate(LEVEL, 0.25);
    instance.state.lock().automation.clear();
    CONTROL
        .host_params
        .lock()
        .unwrap()
        .clone()
        .unwrap()
        .rescan(ParamRescanFlags::VALUES);
    instance.timer();
    assert!(
        instance
            .state
            .lock()
            .automation
            .contains(&Automation::Current(LEVEL.into(), 0.5))
    );
    assert_eq!(instance.param_value(LEVEL), 0.5);
}

#[test]
fn an_audiosuite_pass_renders_offline() {
    let (_plugin, mut instance) = stub(usize::MAX);
    #[allow(
        clippy::unnecessary_cast,
        reason = "the SDK's enums are `i32` under MSVC and `u32` elsewhere"
    )]
    let state = |value: AAX_EProcessingState| (value as i32).to_ne_bytes();
    let kind = AAX_eNotificationEvent_ASProcessingState;
    assert_eq!(
        instance.notify(kind, &state(AAX_eProcessingState_StartPass)),
        AAX_SUCCESS
    );
    instance.notify(kind, &state(AAX_eProcessingState_StopPass));
    // A bounce is reported the other way, and gets the same mode.
    instance.notify(AAX_eNotificationEvent_EnteringOfflineMode, &[]);
    instance.notify(AAX_eNotificationEvent_ExitingOfflineMode, &[]);
    assert_eq!(
        *CONTROL.render_modes.lock().unwrap(),
        [
            PluginRenderMode::Offline,
            PluginRenderMode::Realtime,
            PluginRenderMode::Offline,
            PluginRenderMode::Realtime,
        ]
    );
}
