//! Finding plugins in bundles: their ports, and what a bundle may not name outside
//! itself.

use nova_files::PrivateTempDir;

use super::*;

const MANIFEST: &str = r#"
@prefix lv2: <http://lv2plug.in/ns/lv2core#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
<urn:nova:test:amp> a lv2:Plugin ; lv2:binary <amp.so> ; rdfs:seeAlso <amp.ttl> .
"#;

fn amp_ttl(minor: u32) -> String {
    format!(
        r#"
@prefix lv2: <http://lv2plug.in/ns/lv2core#> .
@prefix doap: <http://usefulinc.com/ns/doap#> .
@prefix foaf: <http://xmlns.com/foaf/0.1/> .
@prefix atom: <http://lv2plug.in/ns/ext/atom#> .
@prefix pprops: <http://lv2plug.in/ns/ext/port-props#> .
@prefix ui: <http://lv2plug.in/ns/extensions/ui#> .
<urn:nova:test:amp> a lv2:Plugin, lv2:AmplifierPlugin ;
    doap:name "Test Amp" ;
    doap:maintainer [ foaf:name "Nova Tests" ] ;
    lv2:minorVersion {minor} ; lv2:microVersion 2 ;
    lv2:requiredFeature <http://lv2plug.in/ns/ext/urid#map> ;
    ui:ui <urn:nova:test:amp#ui> ;
    lv2:port [
        a lv2:InputPort, lv2:ControlPort ;
        lv2:index 2 ; lv2:symbol "gain" ; lv2:name "Gain" ;
        lv2:default 0.0 ; lv2:minimum -90 ; lv2:maximum 24.0 ;
        lv2:portProperty pprops:logarithmic
    ] , [
        a lv2:InputPort, lv2:AudioPort ; lv2:index 0 ; lv2:symbol "in"
    ] , [
        a lv2:OutputPort, lv2:AudioPort ; lv2:index 1 ; lv2:symbol "out" ; lv2:name "Out"
    ] , [
        a lv2:OutputPort, lv2:ControlPort ; lv2:index 3 ; lv2:symbol "latency" ;
        lv2:designation lv2:latency ; lv2:portProperty lv2:integer, pprops:notOnGUI
    ] , [
        a lv2:InputPort, atom:AtomPort ; lv2:index 4 ; lv2:symbol "events" ;
        <http://lv2plug.in/ns/ext/resize-port#minimumSize> 524288 ;
        atom:supports <http://lv2plug.in/ns/ext/midi#MidiEvent>
    ] .
<urn:nova:test:amp#ui> a ui:X11UI ; ui:binary <amp_ui.so> ;
    lv2:requiredFeature <http://lv2plug.in/ns/ext/instance-access> .
"#
    )
}

fn bundle(root: &Path, name: &str, manifest: &str, description: &str) -> PathBuf {
    let bundle = root.join(name);
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("manifest.ttl"), manifest).unwrap();
    std::fs::write(bundle.join("amp.ttl"), description).unwrap();
    // The binaries it names exist: only real files inside the bundle count.
    std::fs::write(bundle.join("amp.so"), b"").unwrap();
    std::fs::write(bundle.join("amp_ui.so"), b"").unwrap();
    bundle
}

#[test]
fn a_bundle_describes_its_plugin_ports_and_ui() {
    let dir = PrivateTempDir::new("nova-lv2-world").unwrap();
    let amp = bundle(dir.path(), "amp.lv2", MANIFEST, &amp_ttl(1));
    let plugins = bundle_plugins(&amp);
    let [plugin] = &plugins[..] else {
        panic!("{plugins:?}")
    };
    assert_eq!(plugin.uri, "urn:nova:test:amp");
    assert_eq!(plugin.name, "Test Amp");
    assert_eq!(plugin.vendor, "Nova Tests");
    assert_eq!(plugin.binary, amp.join("amp.so"));
    assert_eq!(plugin.version_text(), "1.2");
    assert_eq!(
        plugin.classes,
        ["http://lv2plug.in/ns/lv2core#AmplifierPlugin"]
    );
    assert_eq!(
        plugin.required_features,
        ["http://lv2plug.in/ns/ext/urid#map"]
    );
    let indices: Vec<u32> = plugin.ports.iter().map(|port| port.index).collect();
    assert_eq!(indices, [0, 1, 2, 3, 4], "in index order");
    let gain = &plugin.ports[2];
    assert_eq!(
        (
            gain.symbol.as_str(),
            gain.name.as_str(),
            gain.direction,
            gain.kind
        ),
        ("gain", "Gain", Direction::Input, PortKind::Control)
    );
    assert_eq!(
        (gain.default, gain.minimum, gain.maximum),
        (Some(0.0), Some(-90.0), Some(24.0))
    );
    assert!(gain.logarithmic && !gain.hidden);
    assert_eq!(plugin.ports[0].name, "in", "the symbol without a name");
    let latency = plugin.designated(lv2::LATENCY, Direction::Output).unwrap();
    assert!(latency.integer && latency.hidden);
    assert_eq!(
        plugin.ports[4].kind,
        PortKind::Atom {
            midi: true,
            position: false
        }
    );
    assert_eq!(
        plugin.sequence_bytes(),
        524_288,
        "the size the atom port asks for"
    );
    assert_eq!(
        plugin.uis,
        [Ui {
            uri: "urn:nova:test:amp#ui".into(),
            kind: "http://lv2plug.in/ns/extensions/ui#X11UI".into(),
            binary: amp.join("amp_ui.so"),
            required_features: vec!["http://lv2plug.in/ns/ext/instance-access".into()],
            fixed_size: false,
        }]
    );
}

#[test]
fn a_bundle_names_nothing_outside_itself() {
    let dir = PrivateTempDir::new("nova-lv2-outside").unwrap();
    // Its binary is another bundle's: not a plugin of this one.
    let escaping = bundle(
        dir.path(),
        "escaping.lv2",
        &MANIFEST.replace("<amp.so>", "<../elsewhere/amp.so>"),
        &amp_ttl(1),
    );
    assert!(bundle_plugins(&escaping).is_empty());
    // Its description is outside: never read, so the plugin has no name.
    std::fs::write(dir.path().join("outside.ttl"), amp_ttl(1)).unwrap();
    let pointing = bundle(
        dir.path(),
        "pointing.lv2",
        &MANIFEST.replace("<amp.ttl>", "<../outside.ttl>"),
        "",
    );
    assert!(bundle_plugins(&pointing).is_empty());
}

#[test]
fn escaped_dots_and_links_dont_lead_out_of_a_bundle() {
    let dir = PrivateTempDir::new("nova-lv2-escapes").unwrap();
    std::fs::create_dir_all(dir.path().join("elsewhere")).unwrap();
    std::fs::write(dir.path().join("elsewhere/amp.so"), b"").unwrap();
    // `%2E%2E` survives resolving the URI and decodes to `..`.
    let escaped = bundle(
        dir.path(),
        "escaped.lv2",
        &MANIFEST.replace("<amp.so>", "<%2E%2E/elsewhere/amp.so>"),
        &amp_ttl(1),
    );
    assert!(bundle_plugins(&escaped).is_empty());
    // A description linked from outside the bundle isn't read; a binary linked from a
    // library elsewhere, as system packages install them, is the plugin's.
    #[cfg(unix)]
    {
        std::fs::write(dir.path().join("elsewhere/amp.ttl"), amp_ttl(1)).unwrap();
        let linked = bundle(dir.path(), "linked.lv2", MANIFEST, "");
        std::fs::remove_file(linked.join("amp.ttl")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere/amp.ttl"), linked.join("amp.ttl"))
            .unwrap();
        assert!(bundle_plugins(&linked).is_empty());
        let library = bundle(dir.path(), "library.lv2", MANIFEST, &amp_ttl(1));
        std::fs::remove_file(library.join("amp.so")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere/amp.so"), library.join("amp.so"))
            .unwrap();
        let plugins = bundle_plugins(&library);
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].binary, library.join("amp.so"));
    }
}

#[test]
fn older_latency_ports_rate_relative_ranges_and_poorly_described_ports_are_read() {
    let dir = PrivateTempDir::new("nova-lv2-older").unwrap();
    let description = amp_ttl(1)
        .replace(
            "lv2:designation lv2:latency ; lv2:portProperty lv2:integer,",
            "lv2:portProperty lv2:reportsLatency, lv2:integer,",
        )
        .replace("pprops:logarithmic", "pprops:logarithmic, lv2:sampleRate")
        .replace("lv2:maximum 24.0", "lv2:maximum 0.25");
    let amp = bundle(dir.path(), "amp.lv2", MANIFEST, &description);
    let plugins = bundle_plugins(&amp);
    let [plugin] = &plugins[..] else {
        panic!("{plugins:?}")
    };
    let latency = plugin.designated(lv2::LATENCY, Direction::Output).unwrap();
    assert_eq!(latency.symbol, "latency", "marked the older way");
    let gain = &plugin.ports[2];
    assert!(gain.rate_relative);
    assert_eq!(
        super::super::instance::range(gain, 48_000.0),
        (-90.0 * 48_000.0, 12_000.0),
        "fractions of the rate"
    );
    assert!(super::super::instance::loadable(plugin).is_ok());

    // A port with no symbol can't be used, and the plugin can't run without it.
    let broken = bundle(
        dir.path(),
        "broken.lv2",
        MANIFEST,
        &amp_ttl(1).replace(r#"lv2:symbol "in""#, ""),
    );
    let plugins = bundle_plugins(&broken);
    let [plugin] = &plugins[..] else {
        panic!("{plugins:?}")
    };
    assert_eq!((plugin.ports.len(), plugin.ports_listed), (4, 5));
    let refused = super::super::instance::loadable(plugin).unwrap_err();
    assert!(refused.contains("incompletely"), "{refused}");
}

#[test]
fn a_port_names_values_and_gives_its_unit() {
    let dir = PrivateTempDir::new("nova-lv2-units").unwrap();
    let description = amp_ttl(1).replace(
        "lv2:portProperty pprops:logarithmic",
        "lv2:portProperty pprops:logarithmic ;
        <http://lv2plug.in/ns/extensions/units#unit> <http://lv2plug.in/ns/extensions/units#db> ;
        lv2:scalePoint [ <http://www.w3.org/2000/01/rdf-schema#label> \"Unity\" ;
            <http://www.w3.org/1999/02/22-rdf-syntax-ns#value> 0.0 ]",
    );
    let amp = bundle(dir.path(), "amp.lv2", MANIFEST, &description);
    let plugins = bundle_plugins(&amp);
    let gain = &plugins[0].ports[2];
    assert_eq!(gain.unit.as_deref(), Some("dB"));
    assert_eq!(gain.scale_points, [(0.0, "Unity".to_owned())]);
    assert_eq!(
        super::super::units::text(super::super::units::Values::of_port(gain), 0.0).as_deref(),
        Some("Unity")
    );
    assert_eq!(
        super::super::units::text(super::super::units::Values::of_port(gain), -6.0).as_deref(),
        Some("-6.00 dB")
    );
}

#[test]
fn a_ports_group_and_whether_it_is_automated_are_read() {
    let dir = PrivateTempDir::new("nova-lv2-groups").unwrap();
    let description = amp_ttl(1)
        .replace(
            "lv2:portProperty pprops:logarithmic",
            "lv2:portProperty pprops:logarithmic, pprops:notAutomatic ;
            <http://lv2plug.in/ns/ext/port-groups#group> <urn:nova:test:amp#input>",
        )
        .replace(
            "<urn:nova:test:amp#ui> a ui:X11UI",
            "<urn:nova:test:amp#input> a <http://lv2plug.in/ns/ext/port-groups#Group> ;
                lv2:symbol \"input\" ; lv2:name \"Input Stage\" .
            <urn:nova:test:amp#ui> a ui:X11UI",
        );
    let amp = bundle(dir.path(), "amp.lv2", MANIFEST, &description);
    let plugins = bundle_plugins(&amp);
    let gain = &plugins[0].ports[2];
    assert_eq!(gain.group.as_deref(), Some("Input Stage"));
    assert!(gain.not_automatic);
    let out = &plugins[0].ports[1];
    assert_eq!((out.group.as_deref(), out.not_automatic), (None, false));
}

#[test]
fn a_plugin_with_a_midi_input_takes_midi_1_only() {
    let dir = PrivateTempDir::new("nova-lv2-dialects").unwrap();
    let amp = bundle(dir.path(), "amp.lv2", MANIFEST, &amp_ttl(1));
    let plugins = bundle_plugins(&amp);
    let ports = super::super::describe(&plugins[0], 0, None).ports.unwrap();
    assert_eq!((ports.note_inputs, ports.note_outputs), (1, 0));
    assert_eq!(
        (ports.note_dialects_in, ports.note_dialects_out),
        (clap_sys::ext::note_ports::CLAP_NOTE_DIALECT_MIDI, 0)
    );
}

#[test]
fn a_ui_that_says_it_has_one_size_is_known_by_it() {
    let dir = PrivateTempDir::new("nova-lv2-fixed-ui").unwrap();
    let description = amp_ttl(1).replace(
        "lv2:requiredFeature <http://lv2plug.in/ns/ext/instance-access> .",
        "lv2:requiredFeature <http://lv2plug.in/ns/ext/instance-access> ;
        lv2:optionalFeature <http://lv2plug.in/ns/extensions/ui#noUserResize> .",
    );
    let amp = bundle(dir.path(), "amp.lv2", MANIFEST, &description);
    assert!(bundle_plugins(&amp)[0].uis[0].fixed_size);
    let plain = bundle(dir.path(), "plain.lv2", MANIFEST, &amp_ttl(1));
    assert!(!bundle_plugins(&plain)[0].uis[0].fixed_size);
}
