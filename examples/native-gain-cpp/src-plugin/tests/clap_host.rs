//! Nova Native Gain Cpp through its real CLAP entry: a native editor the host can embed.

#[test]
fn offers_an_embedded_editor_of_plugin_toml_size() {
    let host = nova::test_host!(nova_native_gain_cpp, inactive);
    assert_eq!(
        host.has_gui(),
        cfg!(any(target_os = "macos", windows, target_os = "linux")),
        "option = \"native\": a GUI where the example has a view"
    );
}
