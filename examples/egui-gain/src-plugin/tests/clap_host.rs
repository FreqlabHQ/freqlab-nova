//! Nova Egui Gain through its real CLAP entry: an egui editor the host can embed.

#[test]
fn offers_an_embedded_editor_of_plugin_toml_size() {
    let host = nova::test_host!(nova_egui_gain, inactive);
    assert_eq!(
        host.has_gui(),
        cfg!(any(target_os = "macos", windows, target_os = "linux")),
        "option = \"native\": a GUI where baseview has a window"
    );
}
