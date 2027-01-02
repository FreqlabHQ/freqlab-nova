//! Every exporter against the test plugin in `tests/fixtures/plugin`: golden files, the
//! state each file carries (parsed back and compared with the preset), and the formats'
//! own rules (the `.vstpreset` chunk list and MediaBay keys, plist validity, XML
//! well-formedness, REAPER's chunk layout, the Rack's macros and mappings).
//!
//! `NOVA_UPDATE_GOLDEN=1` rewrites `tests/golden` from the exporters.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]

use std::io::Read as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use nova_export::ableton::{self, TemplateKind, Templates};
use nova_export::{ExportError, ExportKind, PluginExport, aupreset, nks, rfxchain, vstpreset};
use quick_xml::Reader;
use quick_xml::events::Event;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugin")
}

fn plugin() -> PluginExport {
    let mut plugins = PluginExport::load(&fixture_dir()).unwrap();
    assert_eq!(plugins.len(), 1);
    plugins.remove(0)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nova-export-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn gunzip(bytes: &[u8]) -> String {
    let mut text = String::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_string(&mut text)
        .unwrap();
    text
}

/// Every event of `xml`, failing on anything malformed.
fn xml_events(xml: &str) -> Vec<Event<'static>> {
    let mut reader = Reader::from_str(xml);
    let mut events = Vec::new();
    let mut depth = 0_i32;
    loop {
        let event = reader
            .read_event()
            .unwrap_or_else(|e| panic!("bad XML: {e}\n{xml}"));
        match &event {
            Event::Eof => break,
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        events.push(event.into_owned());
    }
    assert_eq!(depth, 0, "unbalanced XML");
    events
}

/// The `name` attribute of every empty element called `element`.
fn attributes(events: &[Event], element: &str, name: &str) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Empty(e) | Event::Start(e) if e.name().as_ref() == element => Some(e),
            _ => None,
        })
        .filter_map(|e| {
            e.attributes()
                .flatten()
                .find(|attribute| attribute.key.as_ref() == name)
                .map(|attribute| String::from_utf8_lossy(attribute.value.as_bytes()).into_owned())
        })
        .collect()
}

fn hex_decode(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(u8::is_ascii_hexdigit).collect();
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn every_export_matches_its_golden_files() {
    let plugin = plugin();
    let out = scratch("golden");
    let mut files = Vec::new();
    for kind in ExportKind::ALL {
        let written = if kind == ExportKind::Ableton {
            ableton::export(&plugin, &out.join("ableton"), Templates::AllowTestFixture).unwrap()
        } else {
            nova_export::export(&plugin, kind, &out).unwrap()
        };
        files.extend(written);
    }
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let update = std::env::var_os("NOVA_UPDATE_GOLDEN").is_some_and(|value| value == "1");
    for file in &files {
        let relative = file.strip_prefix(&out).unwrap();
        let bytes = std::fs::read(file).unwrap();
        // Gzip output depends on the compressor's version: compare the XML.
        let (relative, bytes) = match relative.extension().and_then(|e| e.to_str()) {
            Some("adg" | "adv") => (
                relative.with_extension(format!(
                    "{}.xml",
                    relative.extension().unwrap().to_string_lossy()
                )),
                gunzip(&bytes).into_bytes(),
            ),
            _ => (relative.to_path_buf(), bytes),
        };
        let expected = golden.join(&relative);
        if update {
            std::fs::create_dir_all(expected.parent().unwrap()).unwrap();
            std::fs::write(&expected, &bytes).unwrap();
            continue;
        }
        let want = std::fs::read(&expected)
            .unwrap_or_else(|_| panic!("no golden {} (NOVA_UPDATE_GOLDEN=1)", expected.display()));
        assert!(
            want == bytes,
            "{} differs from its golden file (NOVA_UPDATE_GOLDEN=1 after checking the change)",
            relative.display()
        );
    }
    // 2 presets: a .vstpreset, an .aupreset, two FX chains, a Rack and a device preset
    // each, the NKS bundle's two states and nks.json, and the LV2 bundle's two files.
    assert_eq!(files.len(), 2 * 6 + 3 + 2);
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn lv2_presets_carry_the_port_values_by_symbol_and_the_state_chunk() {
    let plugin = plugin();
    let out = scratch("lv2");
    let files = nova_export::export(&plugin, ExportKind::Lv2, &out).unwrap();
    let bundle = out.join("lv2/export-test-presets.lv2");
    assert_eq!(
        files,
        [bundle.join("manifest.ttl"), bundle.join("presets.ttl")]
    );
    let text = std::fs::read_to_string(&files[1]).unwrap();
    let acid = &plugin.presets[0];
    let encoded = base64::engine::general_purpose::STANDARD.encode(&acid.state);
    assert!(text.contains(&format!(
        "<https://nova-tests.com/plugins/export#state> \"{encoded}\""
    )));
    assert!(text.contains("lv2:symbol \"cutoff\" ;\n        pset:value 2000.0"));
    assert!(
        !text.contains("\"bypass\""),
        "the bypass is the host's enabled port"
    );
    assert!(!text.contains("\"meter\""), "outputs aren't saved");
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn preset_states_load_as_nova_state_with_the_preset_values() {
    let plugin = plugin();
    let acid = &plugin.presets[0];
    let chunk = nova_params_state(&acid.state);
    assert_eq!(chunk["plugin"], "com.nova-tests.export");
    assert_eq!(chunk["version"], 2);
    assert_eq!(chunk["params"]["cutoff"], 2000.0);
    assert_eq!(chunk["params"]["mode"], 1.0);
    assert_eq!(chunk["params"]["bypass"], 0.0);
    assert!(
        chunk["params"].get("meter").is_none(),
        "outputs aren't saved"
    );
    assert_eq!(chunk["choices"]["mode"], "bp");
    assert_eq!(chunk["extra"]["lfo"], "triangle");
    let dark = &plugin.presets[1];
    assert_eq!(
        dark.value("resonance"),
        Some(0.2),
        "unset parameters take defaults"
    );
    assert_eq!(dark.author, "Ann");
    assert_eq!(acid.author, "Nova Test Team");
}

fn nova_params_state(bytes: &[u8]) -> serde_json::Value {
    serde_json::from_slice(bytes).unwrap()
}

#[test]
fn vstpreset_carries_the_state_and_mediabay_attributes() {
    let plugin = plugin();
    let preset = &plugin.presets[0];
    let bytes = vstpreset::write(&plugin, preset);
    let file = vstpreset::parse(&bytes).expect("a well-formed chunk list");
    assert_eq!(file.class_id, "3F1B2C4D5E6F4A7B8C9D0E1F2A3B4C5D");
    assert_eq!(file.class_id, plugin.vst3_class_id);
    assert_eq!(
        file.chunk(vstpreset::COMPONENT_CHUNK),
        Some(preset.state.as_slice())
    );
    assert!(
        file.chunk(*b"Cont").is_none(),
        "the controller takes the component state"
    );
    let info = std::str::from_utf8(file.chunk(vstpreset::INFO_CHUNK).unwrap()).unwrap();
    let events = xml_events(info);
    let ids = attributes(&events, "Attribute", "id");
    let values = attributes(&events, "Attribute", "value");
    let attribute = |id: &str| {
        ids.iter()
            .position(|candidate| candidate == id)
            .map(|index| values[index].clone())
    };
    assert_eq!(attribute("MediaType").as_deref(), Some("VstPreset"));
    assert_eq!(attribute("PlugInName").as_deref(), Some("Export Test"));
    assert_eq!(attribute("PlugInCategory").as_deref(), Some("Fx|Filter"));
    assert_eq!(attribute("PlugInVendor").as_deref(), Some("Nova Tests"));
    assert_eq!(attribute("Name").as_deref(), Some("Acid &amp; Squelch"));
    assert_eq!(
        attribute("MusicalInstrument").as_deref(),
        Some("Synth Lead|Analog")
    );
    assert_eq!(
        attribute("MusicalCharacter").as_deref(),
        Some("Squelchy|Analog|Bright")
    );
    assert_eq!(attribute("MediaAuthor").as_deref(), Some("Nova Test Team"));
    assert!(
        attribute("MediaComment")
            .unwrap()
            .contains("&lt;for&gt; &quot;303&quot;")
    );
    // Every attribute is one of the keys MediaBay reads.
    for id in &ids {
        assert!(
            [
                "MediaType",
                "PlugInName",
                "PlugInCategory",
                "PlugInVendor",
                "Name",
                "MusicalInstrument",
                "MusicalCharacter",
                "MediaAuthor",
                "MediaComment",
            ]
            .contains(&id.as_str()),
            "{id}"
        );
    }
    // A free-form category isn't a MediaBay instrument.
    let dark = vstpreset::meta_info(&plugin, &plugin.presets[1]);
    assert!(!dark.contains("MusicalInstrument"), "{dark}");
    // Truncated or corrupt files are refused, never read out of bounds.
    for cut in [0, 10, 47, bytes.len() - 1] {
        assert!(vstpreset::parse(&bytes[..cut]).is_none(), "{cut}");
    }
}

#[test]
fn aupreset_is_a_class_info_property_list() {
    let plugin = plugin();
    let preset = &plugin.presets[1];
    let bytes = aupreset::write(&plugin, preset).unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(
        text.starts_with("<?xml") && text.contains("<!DOCTYPE plist"),
        "{text}"
    );
    xml_events(text);
    let value = plist::Value::from_reader_xml(bytes.as_slice()).unwrap();
    let dictionary = value.as_dictionary().unwrap();
    let int = |key: &str| dictionary[key].as_signed_integer().unwrap();
    assert_eq!(int("version"), 0);
    assert_eq!(
        int("type"),
        i64::from(nova_manifest::fourcc("aufx").unwrap())
    );
    assert_eq!(
        int("subtype"),
        i64::from(nova_manifest::fourcc("ExTs").unwrap())
    );
    assert_eq!(
        int("manufacturer"),
        i64::from(nova_manifest::fourcc("NvTs").unwrap())
    );
    assert_eq!(dictionary["name"].as_string(), Some("Dark"));
    assert_eq!(dictionary["data"].as_data(), Some(preset.state.as_slice()));
    let keys: Vec<&String> = dictionary.keys().collect();
    assert_eq!(
        keys,
        ["data", "manufacturer", "name", "subtype", "type", "version"]
    );
}

/// A REAPER chain's base64 parts: every line decodes on its own, and the parts are the
/// runs between lines that end the encoding (padding) or the block.
fn chain_lines(chain: &str, from: &str) -> Vec<Vec<u8>> {
    let start = chain.find(from).unwrap();
    chain[start..]
        .lines()
        .skip(1)
        .map(str::trim)
        .take_while(|line| !line.starts_with('>') && !line.starts_with('<'))
        .map(|line| {
            assert!(line.len() <= 128 && line.len() % 4 == 0, "{line}");
            base64::engine::general_purpose::STANDARD
                .decode(line)
                .unwrap()
        })
        .collect()
}

#[test]
fn reaper_vst3_chain_holds_the_state_in_reapers_layout() {
    let plugin = plugin();
    let preset = &plugin.presets[0];
    let chain = rfxchain::vst3_chain(&plugin, preset);
    let id = rfxchain::reaper_vst3_id(&plugin.vst3_class_id);
    let first = chain.lines().nth(1).unwrap();
    assert_eq!(
        first,
        format!(
            "<VST \"VST3: Export Test (Nova Tests)\" \"Export Test.vst3\" 0 \"\" {id}{{{}}} \"\"",
            plugin.vst3_class_id
        )
    );
    let lines = chain_lines(&chain, "<VST");
    let header = &lines[0];
    let u32_at =
        |bytes: &[u8], at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    assert_eq!(u32_at(header, 0), id);
    assert_eq!(u32_at(header, 4), 0xfeed_5eee);
    assert_eq!(u32_at(header, 8), 2, "stereo in");
    assert_eq!(u32_at(header, 28), 2, "stereo out");
    let size = u32_at(header, 48) as usize;
    let state: Vec<u8> = lines[1..lines.len() - 1].concat();
    assert_eq!(state.len(), size);
    assert_eq!(u32_at(&state, 0) as usize, preset.state.len());
    assert_eq!(u32_at(&state, 4), 1);
    assert_eq!(&state[8..8 + preset.state.len()], preset.state.as_slice());
    assert_eq!(
        &state[8 + preset.state.len()..],
        &[0; 8],
        "no controller state"
    );
    assert_eq!(lines.last().unwrap(), &[0, 0, 0x10, 0, 0, 0]);
    assert!(chain.contains("\nFXID {") && chain.ends_with("WAK 0 0\n"));
}

#[test]
fn reaper_clap_chain_holds_the_plugin_state() {
    let plugin = plugin();
    let preset = &plugin.presets[1];
    let chain = rfxchain::clap_chain(&plugin, preset);
    assert!(
        chain.contains("<CLAP \"CLAP: Export Test (Nova Tests)\" com.nova-tests.export \"\"\n")
    );
    let state: Vec<u8> = chain_lines(&chain, "<STATE").concat();
    assert_eq!(state, preset.state);
}

fn template(kind: TemplateKind) -> String {
    let file = match kind {
        TemplateKind::Rack => "rack.adg",
        TemplateKind::Device => "device.adv",
    };
    ableton::read_template(&fixture_dir().join("templates/ableton/fixture").join(file)).unwrap()
}

#[test]
fn rack_macros_name_map_and_position_the_page_controls() {
    let plugin = plugin();
    let acid = &plugin.presets[0];
    let xml = ableton::render(
        &template(TemplateKind::Rack),
        &plugin,
        acid,
        TemplateKind::Rack,
        Templates::AllowTestFixture,
    )
    .unwrap();
    let events = xml_events(&xml);
    let names: Vec<String> = (0..16)
        .map(|index| attributes(&events, &format!("MacroDisplayNames.{index}"), "Value")[0].clone())
        .collect();
    // Page one: Cut, Res, Type, (3 empty), Level; page two: depth.
    assert_eq!(&names[..3], ["Cut", "Res", "Type"]);
    assert_eq!(
        names[3], "Macro 4",
        "an empty slot keeps the template's name"
    );
    assert_eq!(names[7], "Level");
    assert_eq!(names[8], "Depth");
    assert_eq!(
        attributes(&events, "NumVisibleMacroControls", "Value"),
        ["9"]
    );
    // The settings in the template's order: cutoff, resonance, mode, depth, level, bypass.
    let mapped = attributes(&events, "MacroControlIndex", "Value");
    assert_eq!(mapped, ["0", "1", "2", "8", "7", "-1"]);
    // Cutoff's macro sweeps 200 Hz..8 kHz; the preset's 2 kHz sits at the taper's
    // position between them.
    let cutoff = plugin.param("cutoff").unwrap();
    let (from, to) = (
        cutoff.host_normalized(200.0),
        cutoff.host_normalized(8000.0),
    );
    let mins = attributes(&events, "Min", "Value");
    assert!(mins.contains(&from.to_string()), "{mins:?}");
    let position = (cutoff.host_normalized(2000.0) - from) / (to - from) * 127.0;
    let manuals = attributes(&events, "Manual", "Value");
    assert_eq!(manuals[0], position.to_string());
    // Depth is reversed and sweeps 80 % down to 20 %: its macro range runs as host values.
    let depth = plugin.param("depth").unwrap();
    let maxs = attributes(&events, "Max", "Value");
    assert!(
        maxs.contains(&depth.host_normalized(20.0).to_string()),
        "{maxs:?}"
    );
    // The state, as hex.
    let start = xml.find("<ProcessorState>").unwrap() + "<ProcessorState>".len();
    let end = xml.find("</ProcessorState>").unwrap();
    assert_eq!(hex_decode(&xml[start..end]), acid.state);
    let controller = xml.find("<ControllerState>").unwrap();
    assert!(xml[controller..].starts_with("<ControllerState></ControllerState>"));
    // A value below the macro's range sits at its start.
    let dark = ableton::render(
        &template(TemplateKind::Rack),
        &plugin,
        &plugin.presets[1],
        TemplateKind::Rack,
        Templates::AllowTestFixture,
    )
    .unwrap();
    assert_eq!(attributes(&xml_events(&dark), "Manual", "Value")[0], "0");
}

#[test]
fn a_parameter_on_two_macro_slots_drives_the_first_and_leaves_the_later_empty() {
    let mut plugin = plugin();
    // Cutoff on page two's second slot as well as page one's first.
    let cutoff = plugin.pages[0].controls[0].clone();
    plugin.pages[1].controls[1] = cutoff;
    let xml = ableton::render(
        &template(TemplateKind::Rack),
        &plugin,
        &plugin.presets[0],
        TemplateKind::Rack,
        Templates::AllowTestFixture,
    )
    .unwrap();
    let events = xml_events(&xml);
    assert_eq!(
        attributes(&events, "MacroDisplayNames.9", "Value"),
        ["Macro 10"]
    );
    let mapped = attributes(&events, "MacroControlIndex", "Value");
    assert_eq!(mapped, ["0", "1", "2", "8", "7", "-1"]);
}

#[test]
fn device_presets_substitute_only_the_state() {
    let plugin = plugin();
    let preset = &plugin.presets[1];
    let xml = ableton::render(
        &template(TemplateKind::Device),
        &plugin,
        preset,
        TemplateKind::Device,
        Templates::AllowTestFixture,
    )
    .unwrap();
    xml_events(&xml);
    let start = xml.find("<ProcessorState>").unwrap() + "<ProcessorState>".len();
    let end = xml.find("</ProcessorState>").unwrap();
    assert_eq!(hex_decode(&xml[start..end]), preset.state);
    // Everything else is the template's.
    let strip = |text: &str| {
        let start = text.find("<ProcessorState>").unwrap();
        let end = text.find("</ControllerState>").unwrap();
        format!("{}{}", &text[..start], &text[end..])
    };
    assert_eq!(strip(&xml), strip(&template(TemplateKind::Device)));
}

#[cfg(unix)]
#[test]
fn an_unreadable_ableton_template_folder_is_an_io_error_not_a_missing_template() {
    use std::os::unix::fs::PermissionsExt;
    let mut plugin = plugin();
    plugin.templates = scratch("ableton-unreadable");
    let folder = plugin.templates.join("ableton");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
    let error = nova_export::export(
        &plugin,
        ExportKind::Ableton,
        &scratch("ableton-unreadable-out"),
    );
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    let error = error.unwrap_err();
    assert!(matches!(error, ExportError::Io { .. }), "{error}");
}

#[test]
fn ableton_export_refuses_without_a_live_saved_template() {
    let mut plugin = plugin();
    // The fixture isn't a Live file.
    let error = ableton::export(&plugin, &scratch("ableton-refuse"), Templates::LiveSaved)
        .unwrap_err()
        .to_string();
    assert!(error.contains("not a file Live saved"), "{error}");
    // No template at all: instructions.
    plugin.templates = scratch("no-templates");
    let error =
        nova_export::export(&plugin, ExportKind::Ableton, &scratch("ableton-none")).unwrap_err();
    assert!(matches!(error, ExportError::MissingTemplate(_)), "{error}");
    let message = error.to_string();
    assert!(
        message.contains("Configure") && message.contains("rack.adg"),
        "{message}"
    );
}

#[test]
fn rack_templates_missing_a_mapping_entry_are_refused() {
    let plugin = plugin();
    // Drop the depth parameter's settings: macro 9 has nothing to map.
    let template = template(TemplateKind::Rack);
    let start = template.find("<Id Value=\"2121637610\" />").unwrap();
    let open = template[..start]
        .rfind("<PluginParameterSettings>")
        .unwrap();
    let close = template[start..]
        .find("</PluginParameterSettings>")
        .unwrap()
        + start
        + "</PluginParameterSettings>".len();
    let without = format!("{}{}", &template[..open], &template[close..]);
    let error = ableton::render(
        &without,
        &plugin,
        &plugin.presets[0],
        TemplateKind::Rack,
        Templates::AllowTestFixture,
    )
    .unwrap_err();
    assert!(
        error.contains("Id 2121637610") && error.contains("Configure"),
        "{error}"
    );
    // A template with two plugins is ambiguous.
    let doubled = template.replacen("</DevicePresets>", "<ProcessorState /></DevicePresets>", 1);
    let error = ableton::render(
        &doubled,
        &plugin,
        &plugin.presets[0],
        TemplateKind::Rack,
        Templates::AllowTestFixture,
    )
    .unwrap_err();
    assert!(error.contains("exactly one ProcessorState"), "{error}");
}

#[test]
fn nks_bundle_lists_pages_presets_and_state_files() {
    let plugin = plugin();
    let out = scratch("nks");
    let files = nova_export::export(&plugin, ExportKind::Nks, &out).unwrap();
    let dir = out.join("nks/Export Test");
    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("nks.json")).unwrap()).unwrap();
    assert_eq!(document["format"], nks::FORMAT);
    assert_eq!(document["version"], nks::VERSION);
    assert_eq!(document["plugin"]["au"]["subtype"], "ExTs");
    assert_eq!(document["plugin"]["kind"], "effect");
    let pages = document["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 2);
    for page in pages {
        assert_eq!(page["controls"].as_array().unwrap().len(), 8);
    }
    assert_eq!(pages[0]["controls"][0]["label"], "Cut");
    assert_eq!(
        pages[0]["controls"][0]["range"],
        serde_json::json!([200.0, 8000.0])
    );
    assert!(pages[0]["controls"][3].is_null());
    assert_eq!(pages[1]["key"], "mod");
    for (preset, exported) in document["presets"]
        .as_array()
        .unwrap()
        .iter()
        .zip(&plugin.presets)
    {
        let state = std::fs::read(dir.join(preset["state"].as_str().unwrap())).unwrap();
        assert_eq!(state, exported.state);
        assert_eq!(preset["tags"], serde_json::json!(exported.tags));
    }
    assert_eq!(files.len(), 3);
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn the_examples_export() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    for (example, presets, pages) in [("gain", 3, 1), ("drive", 3, 1), ("synth", 3, 2)] {
        let plugins = PluginExport::load(&examples.join(example).join("src-plugin")).unwrap();
        let plugin = &plugins[0];
        assert_eq!(
            (plugin.presets.len(), plugin.pages.len()),
            (presets, pages),
            "{example}"
        );
        let out = scratch(&format!("example-{example}"));
        for kind in [
            ExportKind::Vst3,
            ExportKind::Au,
            ExportKind::Reaper,
            ExportKind::Nks,
        ] {
            let files = nova_export::export(plugin, kind, &out).unwrap();
            assert!(!files.is_empty(), "{example} {kind:?}");
        }
        let _ = std::fs::remove_dir_all(&out);
    }
}
