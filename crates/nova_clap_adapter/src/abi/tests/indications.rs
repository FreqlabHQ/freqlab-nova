//! CLAP param-indication: the host's mapping and automation states reach the plugin.

use super::*;

#[test]
fn the_hosts_param_indications_reach_the_plugin() {
    use clap_sys::color::clap_color;
    use clap_sys::ext::param_indication::{
        CLAP_EXT_PARAM_INDICATION, CLAP_PARAM_INDICATION_AUTOMATION_NONE,
        CLAP_PARAM_INDICATION_AUTOMATION_OVERRIDING, CLAP_PARAM_INDICATION_AUTOMATION_PLAYING,
        CLAP_PARAM_INDICATION_AUTOMATION_PRESENT, CLAP_PARAM_INDICATION_AUTOMATION_RECORDING,
        clap_plugin_param_indication,
    };
    let (registration, log) = plugin(Behaviour::default());
    let instance = create(registration, ptr::null());
    let plugin = handle(&instance);
    // A host asking before init gets nothing: there is no runtime yet.
    assert!(
        extension::<clap_plugin_param_indication>(&instance, CLAP_EXT_PARAM_INDICATION).is_none()
    );
    // SAFETY: the instance's own plugin.
    assert!(unsafe { plugin_init(plugin) });
    let extension = extension::<clap_plugin_param_indication>(&instance, CLAP_EXT_PARAM_INDICATION)
        .expect("offered after init");
    let set_mapping = extension.set_mapping.expect("set_mapping");
    let set_automation = extension.set_automation.expect("set_automation");

    let red = clap_color {
        alpha: 255,
        red: 200,
        green: 10,
        blue: 20,
    };
    // SAFETY: the instance's own plugin (or null, which is ignored), with colours and
    // strings that are null or valid for each call.
    unsafe {
        set_mapping(
            plugin,
            3,
            true,
            &red,
            c"CC 74".as_ptr(),
            c"Filter knob".as_ptr(),
        );
        // No colour, an empty label and no description all read as none.
        set_mapping(plugin, 3, false, ptr::null(), c"".as_ptr(), ptr::null());
        set_automation(
            plugin,
            5,
            CLAP_PARAM_INDICATION_AUTOMATION_NONE,
            ptr::null(),
        );
        set_automation(plugin, 5, CLAP_PARAM_INDICATION_AUTOMATION_PRESENT, &red);
        set_automation(
            plugin,
            5,
            CLAP_PARAM_INDICATION_AUTOMATION_PLAYING,
            ptr::null(),
        );
        set_automation(
            plugin,
            5,
            CLAP_PARAM_INDICATION_AUTOMATION_RECORDING,
            ptr::null(),
        );
        set_automation(
            plugin,
            5,
            CLAP_PARAM_INDICATION_AUTOMATION_OVERRIDING,
            ptr::null(),
        );
        // A state from a newer CLAP reads as none rather than reaching the plugin raw.
        set_automation(plugin, 5, 99, ptr::null());
        // A null plugin pointer is ignored.
        set_automation(
            ptr::null(),
            5,
            CLAP_PARAM_INDICATION_AUTOMATION_PLAYING,
            ptr::null(),
        );
    }
    assert_eq!(
        log.calls(),
        [
            "mapping 3 true Some([200, 10, 20, 255]) Some(\"CC 74\") Some(\"Filter knob\")",
            "mapping 3 false None None None",
            "automation 5 None None",
            "automation 5 Present Some([200, 10, 20, 255])",
            "automation 5 Playing None",
            "automation 5 Recording None",
            "automation 5 Overriding None",
            "automation 5 None None",
        ]
    );
}
