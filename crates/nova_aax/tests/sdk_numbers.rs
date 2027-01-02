//! The AAX numbers `nova_manifest::aax` commits (stem formats, categories, meter types),
//! held to the constants generated from the developer's SDK. Built only with an AAX SDK
//! (`NOVA_AAX_SDK`).

#![cfg(nova_aax_sdk)]

use nova_aax::sys::*;
use nova_manifest::aax;

/// Every stem format a layout can become, by its SDK name.
const STEM_FORMATS: &[(&str, AAX_EStemFormat)] = &[
    ("AAX_eStemFormat_Mono", AAX_eStemFormat_Mono),
    ("AAX_eStemFormat_Stereo", AAX_eStemFormat_Stereo),
    ("AAX_eStemFormat_LCR", AAX_eStemFormat_LCR),
    ("AAX_eStemFormat_LCRS", AAX_eStemFormat_LCRS),
    ("AAX_eStemFormat_Quad", AAX_eStemFormat_Quad),
    ("AAX_eStemFormat_5_0", AAX_eStemFormat_5_0),
    ("AAX_eStemFormat_5_1", AAX_eStemFormat_5_1),
    ("AAX_eStemFormat_6_0", AAX_eStemFormat_6_0),
    ("AAX_eStemFormat_6_1", AAX_eStemFormat_6_1),
    ("AAX_eStemFormat_7_0_DTS", AAX_eStemFormat_7_0_DTS),
    ("AAX_eStemFormat_7_1_DTS", AAX_eStemFormat_7_1_DTS),
    ("AAX_eStemFormat_7_0_2", AAX_eStemFormat_7_0_2),
    ("AAX_eStemFormat_7_1_2", AAX_eStemFormat_7_1_2),
    ("AAX_eStemFormat_5_1_2", AAX_eStemFormat_5_1_2),
    ("AAX_eStemFormat_5_1_4", AAX_eStemFormat_5_1_4),
    ("AAX_eStemFormat_7_0_4", AAX_eStemFormat_7_0_4),
    ("AAX_eStemFormat_7_1_4", AAX_eStemFormat_7_1_4),
    ("AAX_eStemFormat_7_1_6", AAX_eStemFormat_7_1_6),
    ("AAX_eStemFormat_9_1_6", AAX_eStemFormat_9_1_6),
    ("AAX_eStemFormat_Ambi_1_ACN", AAX_eStemFormat_Ambi_1_ACN),
    ("AAX_eStemFormat_Ambi_2_ACN", AAX_eStemFormat_Ambi_2_ACN),
    ("AAX_eStemFormat_Ambi_3_ACN", AAX_eStemFormat_Ambi_3_ACN),
    ("AAX_eStemFormat_Ambi_4_ACN", AAX_eStemFormat_Ambi_4_ACN),
    ("AAX_eStemFormat_Ambi_5_ACN", AAX_eStemFormat_Ambi_5_ACN),
    ("AAX_eStemFormat_Ambi_6_ACN", AAX_eStemFormat_Ambi_6_ACN),
    ("AAX_eStemFormat_Ambi_7_ACN", AAX_eStemFormat_Ambi_7_ACN),
];

#[test]
fn every_layouts_stem_format_is_the_sdks() {
    for layout in aax::aax_layout_names().split(", ") {
        let name = aax::aax_stem_format_name(layout)
            .unwrap_or_else(|| panic!("{layout} names no stem format"));
        let (_, sdk) = STEM_FORMATS
            .iter()
            .find(|(sdk_name, _)| *sdk_name == name)
            .unwrap_or_else(|| panic!("{name} ({layout}) is missing from this test's table"));
        assert_eq!(
            aax::aax_stem_format_value(layout).ok(),
            Some(*sdk),
            "{layout}"
        );
    }
    assert_eq!(
        aax::aax_stem_format_value("none").ok(),
        Some(AAX_eStemFormat_None)
    );
    assert_eq!(aax::aax_aux_stem_format(1), Some(AAX_eStemFormat_Mono));
    assert_eq!(aax::aax_aux_stem_format(2), Some(AAX_eStemFormat_Stereo));
}

#[test]
fn every_category_bit_is_the_sdks() {
    for (category, sdk) in [
        ("eq", AAX_ePlugInCategory_EQ),
        ("dynamics", AAX_ePlugInCategory_Dynamics),
        ("pitch-shift", AAX_ePlugInCategory_PitchShift),
        ("reverb", AAX_ePlugInCategory_Reverb),
        ("delay", AAX_ePlugInCategory_Delay),
        ("modulation", AAX_ePlugInCategory_Modulation),
        ("harmonic", AAX_ePlugInCategory_Harmonic),
        ("noise-reduction", AAX_ePlugInCategory_NoiseReduction),
        ("dither", AAX_ePlugInCategory_Dither),
        ("sound-field", AAX_ePlugInCategory_SoundField),
        ("hardware-generator", AAX_ePlugInCategory_HWGenerators),
        ("software-generator", AAX_ePlugInCategory_SWGenerators),
        ("wrapped-plugin", AAX_ePlugInCategory_WrappedPlugin),
        ("effect", AAX_ePlugInCategory_Effect),
        ("midi-effect", AAX_ePlugInCategory_MIDIEffect),
    ] {
        assert_eq!(
            aax::aax_category_bits(category).ok(),
            Some(sdk),
            "{category}"
        );
    }
}

#[test]
fn every_meter_type_is_the_sdks() {
    let sdk = [
        ("input", AAX_eMeterType_Input),
        ("output", AAX_eMeterType_Output),
        ("gain-reduction", AAX_eMeterType_CLGain),
        ("expander-gain-reduction", AAX_eMeterType_EGGain),
        ("analysis", AAX_eMeterType_Analysis),
        ("other", AAX_eMeterType_Other),
    ];
    assert_eq!(aax::METER_KINDS.len(), sdk.len());
    for (kind, value) in sdk {
        assert_eq!(aax::aax_meter_type(kind).ok(), Some(value), "{kind}");
    }
}
