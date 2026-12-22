//! Every bundle's `Info.plist`, compared with the same documents as XML text in
//! `fixtures/info_plists`, kept as files so a change to one shows in a diff.

use super::{aax_native, au_native, auv3_native, clap_bundle, standalone_native, vst3_native};
use crate::commands::plist::Dict;
use crate::metadata::PluginMetadata;
use crate::settings::macos_deployment_target;
use crate::targets::Auv3Platform;

fn metadata() -> PluginMetadata {
    let mut metadata = crate::metadata::tests::metadata();
    metadata.copyright = "Copyright Example & Sons <2026>".into();
    metadata
}

fn without_tags(mut metadata: PluginMetadata) -> PluginMetadata {
    metadata.plugins[0].clap_features.clear();
    metadata
}

#[track_caller]
fn assert_matches(info: Dict, fixture: &str) {
    let expected = fixture.replace("{DEPLOYMENT_TARGET}", &macos_deployment_target());
    assert_eq!(info.to_document(), expected);
}

const CONTAINER: &str = "com.example.test-plugin.standalone";

#[test]
fn clap() {
    assert_matches(
        clap_bundle::info_plist(&metadata()),
        include_str!("../../../fixtures/info_plists/clap.plist"),
    );
}

#[test]
fn vst3() {
    assert_matches(
        vst3_native::info_plist(&metadata()),
        include_str!("../../../fixtures/info_plists/vst3.plist"),
    );
}

#[test]
fn aax() {
    assert_matches(
        aax_native::info_plist(&metadata()),
        include_str!("../../../fixtures/info_plists/aax.plist"),
    );
}

#[test]
fn au_with_and_without_tags_and_network_use() {
    assert_matches(
        au_native::info_plist(&metadata(), true),
        include_str!("../../../fixtures/info_plists/au.plist"),
    );
    assert_matches(
        au_native::info_plist(&without_tags(metadata()), false),
        include_str!("../../../fixtures/info_plists/au_without_tags_or_network.plist"),
    );
}

#[test]
fn standalone_with_and_without_an_audio_input() {
    let metadata = metadata();
    let mut plugin = metadata.plugins[0].clone();
    assert_matches(
        standalone_native::info_plist(&metadata, &plugin),
        include_str!("../../../fixtures/info_plists/standalone.plist"),
    );
    plugin.standalone_audio_input = false;
    assert_matches(
        standalone_native::info_plist(&metadata, &plugin),
        include_str!("../../../fixtures/info_plists/standalone_without_input.plist"),
    );
}

#[test]
fn auv3_extension_and_ios_container() {
    assert_matches(
        auv3_native::appex_info_plist(&metadata(), CONTAINER, Auv3Platform::Macos),
        include_str!("../../../fixtures/info_plists/auv3_appex_macos.plist"),
    );
    assert_matches(
        auv3_native::appex_info_plist(&without_tags(metadata()), CONTAINER, Auv3Platform::Ios),
        include_str!("../../../fixtures/info_plists/auv3_appex_ios.plist"),
    );
    assert_matches(
        auv3_native::ios_app_info_plist(&metadata(), CONTAINER, Auv3Platform::IosSimulator),
        include_str!("../../../fixtures/info_plists/auv3_app_ios.plist"),
    );
}
