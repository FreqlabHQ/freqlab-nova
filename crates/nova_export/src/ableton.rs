//! Ableton Live Racks (`.adg`) and device presets (`.adv`), made from templates Live
//! itself saved: one per plugin and Live major version, at
//! `templates/ableton/<live-version>/rack.adg` and `device.adv` beside plugin.toml.
//!
//! Live's files are gzipped XML whose schema Ableton doesn't publish. A `PluginDevice`
//! written from scratch can crash Live, so this never writes one: it copies the template
//! and substitutes only
//!
//! - the plugin state: the text of the template's one `ProcessorState` (hex, as Live
//!   stores a VST3 component's state), and an empty `ControllerState`;
//! - in a Rack, the 16 macros: `MacroDisplayNames.N` (the control's label),
//!   `MacroControls.N`'s `Manual` value and its initial `FloatEvent` (where the preset
//!   puts the control, 0 to 127);
//! - the mappings: each `PluginParameterSettings` whose `Id` is a control's host ID gets
//!   that macro as `MacroControlIndex` and the control's range, as 0..1 host values, in
//!   `MidiControllerRange` `Min` and `Max`; every other one is unmapped (-1);
//! - `NumVisibleMacroControls`, when the template has it.
//!
//! Macro N is the Nth slot of the pages, in order: page one's eight controls are macros 1
//! to 8, page two's are 9 to 16. Live maps a parameter to one macro, so a parameter on
//! more than one of those slots gets the first, and its later slots are left empty. A
//! template that lacks any element a preset needs is refused with the element named, so a
//! Live version that stores things differently fails loudly instead of writing a broken
//! Rack.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use quick_xml::{Reader, Writer, XmlVersion};

use crate::{ExportError, ExportPreset, PluginExport, Result, write_file};

/// Macros a Live 11 or 12 Rack has.
pub const MACROS: usize = 16;
/// The `Creator` of the hand-written test fixture (`tests/fixtures/ableton`), which only
/// [`Templates::AllowTestFixture`] accepts.
pub const FIXTURE_CREATOR: &str = "Nova test fixture";
/// A Live-saved file's `Creator` starts with this.
const LIVE_CREATOR: &str = "Ableton Live ";

/// Which templates [`export`] accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Templates {
    /// Only files Live saved (`Creator="Ableton Live ..."`). `nova export` uses this.
    LiveSaved,
    /// Also the hand-written fixture, for the engine's own tests.
    AllowTestFixture,
}

/// What a template is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateKind {
    /// `rack.adg`: a Rack holding the plugin, with macros.
    Rack,
    /// `device.adv`: the plugin's own device preset.
    Device,
}

impl TemplateKind {
    fn file(self) -> &'static str {
        match self {
            Self::Rack => "rack.adg",
            Self::Device => "device.adv",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Rack => "adg",
            Self::Device => "adv",
        }
    }
}

/// Writes `<out>/<live-version>/<plugin>/<preset>.adg` (and `.adv`) for every template in
/// `plugin.templates/ableton`.
///
/// # Errors
///
/// - [`ExportError::MissingTemplate`] when no `<live-version>/rack.adg` or `device.adv`
///   is there; the message says how to save one in Live.
/// - [`ExportError::Io`] when a template can't be read or a file can't be written.
/// - [`ExportError::Template`] when a template is too large, isn't UTF-8 XML, isn't
///   accepted by `templates`, or lacks an element a preset needs (see [`render`]).
pub fn export(plugin: &PluginExport, out: &Path, templates: Templates) -> Result<Vec<PathBuf>> {
    let root = plugin.templates.join("ableton");
    let io = |error| ExportError::Io {
        path: root.clone(),
        error,
    };
    let mut found = Vec::new();
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => Some(entries),
        // No folder is no template: `MissingTemplate` below says how to save one.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(io(error)),
    };
    if let Some(entries) = entries {
        let mut versions = Vec::new();
        for entry in entries {
            let path = entry.map_err(io)?.path();
            if path.is_dir() {
                versions.push(path);
            }
        }
        versions.sort();
        for version in versions {
            for kind in [TemplateKind::Rack, TemplateKind::Device] {
                let path = version.join(kind.file());
                if path.is_file() {
                    found.push((version.clone(), kind, path));
                }
            }
        }
    }
    if found.is_empty() {
        return Err(ExportError::MissingTemplate(missing_template(
            plugin, &root,
        )));
    }
    let mut written = Vec::new();
    for (version, kind, path) in found {
        let template = read_template(&path)?;
        let version = version.file_name().unwrap_or_default().to_string_lossy();
        let dir = out
            .join(version.as_ref())
            .join(crate::file_name(&plugin.name));
        for (preset, name) in plugin.presets.iter().zip(plugin.preset_file_names()) {
            let xml = render(&template, plugin, preset, kind, templates).map_err(|message| {
                ExportError::Template {
                    path: path.clone(),
                    message,
                }
            })?;
            written.push(write_file(
                &dir.join(format!("{name}.{}", kind.extension())),
                &gzip(xml.as_bytes()).map_err(|error| ExportError::Io {
                    path: path.clone(),
                    error,
                })?,
            )?);
        }
    }
    Ok(written)
}

fn missing_template(plugin: &PluginExport, root: &Path) -> String {
    format!(
        "no Live-saved template in {root}. `nova export ableton` builds Racks only from files Live \
         saved itself (a device written from nothing has crashed Live). To save one, in Live:\n\
         1. Put {name} (VST3) on a track, then group it into a Rack (Cmd/Ctrl-G).\n\
         2. Click the plugin's Configure button and click each parameter on your remote pages, \
         so the Rack lists them (Live lists every parameter of a plugin with 64 or fewer).\n\
         3. Save the Rack (the save icon in its title bar), and copy the .adg from your User \
         Library to {root}/<live-major-version>/rack.adg (for example {root}/12/rack.adg).\n\
         4. For device presets, save the plugin device itself the same way and copy the .adv \
         to {root}/<live-major-version>/device.adv.\n\
         The template is a file of your own plugin, so you may commit it. Exports work with \
         the Live versions you saved templates in.",
        root = root.display(),
        name = plugin.name,
    )
}

/// The most a template may unpack to. Live's own device files are a few megabytes; a
/// gzip stream can claim to hold any amount.
pub const MAX_TEMPLATE_BYTES: usize = 64 << 20;

/// A template's XML: gunzipped, or as it is when it isn't gzip (the test fixture).
/// Refuses one over [`MAX_TEMPLATE_BYTES`].
///
/// # Errors
///
/// [`ExportError::Io`] when the file can't be read or its gzip stream is corrupt, and
/// [`ExportError::Template`] when it unpacks to more than [`MAX_TEMPLATE_BYTES`] or
/// isn't UTF-8.
pub fn read_template(path: &Path) -> Result<String> {
    let io = |error| ExportError::Io {
        path: path.to_path_buf(),
        error,
    };
    let bytes = std::fs::read(path).map_err(io)?;
    let xml = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut xml = Vec::new();
        flate2::read::GzDecoder::new(bytes.as_slice())
            .take(MAX_TEMPLATE_BYTES as u64 + 1)
            .read_to_end(&mut xml)
            .map_err(io)?;
        xml
    } else {
        bytes
    };
    if xml.len() > MAX_TEMPLATE_BYTES {
        return Err(ExportError::Template {
            path: path.to_path_buf(),
            message: format!("larger than {} MiB unpacked", MAX_TEMPLATE_BYTES >> 20),
        });
    }
    String::from_utf8(xml).map_err(|_| ExportError::Template {
        path: path.to_path_buf(),
        message: "not UTF-8 XML".into(),
    })
}

/// Gzip as Live writes its files (no name, no time, so exports are reproducible).
///
/// # Errors
///
/// Only an I/O error from the in-memory encoder, which in practice doesn't happen.
pub fn gzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes)?;
    encoder.finish()
}

/// One macro: the control on that slot of the pages.
struct Macro {
    label: String,
    param_id: u32,
    /// The control's range as host values.
    range: (f64, f64),
    /// Where the preset puts the macro, 0 to 127.
    position: f64,
}

/// The 16 macros for `preset`: slot N of the pages in order, each parameter on the first
/// slot it is on only (Live maps a parameter to one macro).
fn macros(plugin: &PluginExport, preset: &ExportPreset) -> Vec<Option<Macro>> {
    let mut placed = BTreeSet::new();
    let mut macros: Vec<Option<Macro>> = plugin
        .pages
        .iter()
        .flat_map(|page| page.controls.iter())
        .take(MACROS)
        .map(|control| {
            let control = control
                .as_ref()
                .filter(|control| placed.insert(control.id))?;
            let param = plugin.param(&control.param)?;
            let from = param.host_normalized(control.range.0);
            let to = param.host_normalized(control.range.1);
            let value = param.host_normalized(preset.value(&param.key).unwrap_or(param.default));
            let span = to - from;
            let fraction = if span.abs() > f64::EPSILON {
                ((value - from) / span).clamp(0.0, 1.0)
            } else {
                0.0
            };
            Some(Macro {
                label: control.label.clone(),
                param_id: control.id,
                range: (from, to),
                position: fraction * 127.0,
            })
        })
        .collect();
    macros.resize_with(MACROS, || None);
    macros
}

/// The state as Live stores binary: uppercase hex, 80 digits a line.
fn hex_lines(bytes: &[u8]) -> Vec<String> {
    bytes
        .chunks(40)
        .map(|chunk| chunk.iter().map(|byte| format!("{byte:02X}")).collect())
        .collect()
}

fn attribute(element: &BytesStart, name: &str) -> Option<String> {
    element
        .attributes()
        .flatten()
        .find(|attribute| attribute.key.as_ref() == name)
        .and_then(|attribute| attribute.normalized_value(XmlVersion::Explicit1_0).ok())
        .map(Cow::into_owned)
}

/// `element` with its `Value` attribute set to `value` (other attributes kept).
fn with_value(element: &BytesStart, value: &str) -> BytesStart<'static> {
    let mut out = BytesStart::new(element.name().as_ref().to_string());
    for attribute in element.attributes().flatten() {
        if attribute.key.as_ref() != "Value" {
            out.push_attribute(attribute);
        }
    }
    out.push_attribute(("Value", value));
    out.into_owned()
}

fn number(value: f64) -> String {
    // Live writes plain decimals; Rust's shortest round-trip form is one.
    let text = format!("{value}");
    if text.contains('e') {
        format!("{value:.12}")
    } else {
        text
    }
}

/// The macro index `N` in an element named `<prefix>N`.
fn indexed(name: &str, prefix: &str) -> Option<usize> {
    name.strip_prefix(prefix)?.parse().ok()
}

/// What the substitution saw, to refuse a template that lacked something.
#[derive(Default)]
struct Seen {
    creator: Option<String>,
    processor_states: usize,
    names: BTreeSet<usize>,
    manuals: BTreeSet<usize>,
    mapped: BTreeSet<u32>,
}

/// The template's XML with `preset` substituted (see the module docs).
///
/// # Errors
///
/// A message naming the problem when the XML is malformed or an element isn't closed,
/// the root's `Creator` isn't Live's (or, with [`Templates::AllowTestFixture`], the
/// fixture's), the template hasn't exactly one `ProcessorState`, or, for a Rack, it lacks
/// a macro's `MacroDisplayNames.N`, `MacroControls.N/Manual` or the
/// `PluginParameterSettings` of a macro's parameter.
pub fn render(
    template: &str,
    plugin: &PluginExport,
    preset: &ExportPreset,
    kind: TemplateKind,
    templates: Templates,
) -> std::result::Result<String, String> {
    let macros = match kind {
        TemplateKind::Rack => macros(plugin, preset),
        TemplateKind::Device => Vec::new(),
    };
    let mut reader = Reader::from_str(template);
    let mut writer = Writer::new(Vec::new());
    let mut stack: Vec<String> = Vec::new();
    let mut seen = Seen::default();
    loop {
        match reader.read_event().map_err(xml_error)? {
            Event::Eof => break,
            Event::Start(element) => {
                let name = element.name().as_ref().to_string();
                if stack.is_empty() {
                    seen.creator = attribute(&element, "Creator");
                }
                match name.as_str() {
                    "PluginParameterSettings" => {
                        // Buffered whole: its `Id` decides what the rest becomes.
                        let mut events = vec![Event::Start(element.into_owned())];
                        events.extend(read_content(&mut reader)?);
                        for event in parameter_settings(events, &macros, &mut seen) {
                            emit(&mut writer, event)?;
                        }
                    }
                    "ProcessorState" | "ControllerState" => {
                        read_content(&mut reader)?;
                        let state: &[u8] = if name == "ProcessorState" {
                            seen.processor_states += 1;
                            &preset.state
                        } else {
                            &[]
                        };
                        emit_state(&mut writer, &name, state, stack.len())?;
                    }
                    _ => {
                        stack.push(name);
                        emit(&mut writer, Event::Start(element))?;
                    }
                }
            }
            Event::Empty(element) => {
                let name = element.name().as_ref().to_string();
                if stack.is_empty() {
                    seen.creator = attribute(&element, "Creator");
                }
                if name == "ProcessorState" {
                    seen.processor_states += 1;
                    emit_state(&mut writer, &name, &preset.state, stack.len())?;
                    continue;
                }
                let element = substitute(&name, element, &stack, &macros, &mut seen);
                emit(&mut writer, Event::Empty(element))?;
            }
            Event::End(element) => {
                stack.pop();
                emit(&mut writer, Event::End(element))?;
            }
            other => emit(&mut writer, other)?,
        }
    }
    check(&seen, &macros, kind, templates)?;
    String::from_utf8(writer.into_inner()).map_err(|_| "the output isn't UTF-8".into())
}

fn xml_error(error: impl std::fmt::Display) -> String {
    format!("XML: {error}")
}

fn emit(writer: &mut Writer<Vec<u8>>, event: Event) -> std::result::Result<(), String> {
    writer.write_event(event).map_err(xml_error)
}

/// `<name>` with `state` as hex lines indented one deeper than the element, as Live
/// writes binary.
fn emit_state(
    writer: &mut Writer<Vec<u8>>,
    name: &str,
    state: &[u8],
    depth: usize,
) -> std::result::Result<(), String> {
    emit(writer, Event::Start(BytesStart::new(name)))?;
    if !state.is_empty() {
        let indent = "\t".repeat(depth + 1);
        let mut text = String::new();
        for line in hex_lines(state) {
            text.push('\n');
            text.push_str(&indent);
            text.push_str(&line);
        }
        text.push('\n');
        text.push_str(&"\t".repeat(depth));
        emit(writer, Event::Text(BytesText::new(&text)))?;
    }
    emit(writer, Event::End(BytesEnd::new(name)))
}

/// The events up to and including the end of the element just started.
fn read_content(reader: &mut Reader<&[u8]>) -> std::result::Result<Vec<Event<'static>>, String> {
    let mut events = Vec::new();
    let mut depth = 1;
    while depth > 0 {
        let event = reader.read_event().map_err(xml_error)?;
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            Event::Eof => return Err("an element isn't closed".into()),
            _ => {}
        }
        events.push(event.into_owned());
    }
    Ok(events)
}

/// An empty element in a Rack's macro section, with the preset's value.
fn substitute<'a>(
    name: &str,
    element: BytesStart<'a>,
    stack: &[String],
    macros: &[Option<Macro>],
    seen: &mut Seen,
) -> BytesStart<'a> {
    if let Some(index) = indexed(name, "MacroDisplayNames.") {
        seen.names.insert(index);
        return match macros.get(index) {
            Some(Some(macro_)) => with_value(&element, &macro_.label),
            _ => element,
        };
    }
    if name == "NumVisibleMacroControls" {
        return match macros.iter().rposition(Option::is_some) {
            Some(last) => with_value(&element, &(last + 1).to_string()),
            None => element,
        };
    }
    // `MacroControls.N/Manual`, and its initial value
    // `MacroControls.N/ArrangerAutomation/Events/FloatEvent`.
    let macro_at = |back: usize| {
        let at = stack.len().checked_sub(back)?;
        indexed(&stack[at], "MacroControls.")
    };
    let under = |path: [&str; 2]| stack.len() >= 2 && stack[stack.len() - 2..] == path;
    let index = match name {
        "Manual" => macro_at(1),
        "FloatEvent" if under(["ArrangerAutomation", "Events"]) => macro_at(3),
        _ => None,
    };
    let Some(index) = index else {
        return element;
    };
    if name == "Manual" {
        seen.manuals.insert(index);
    }
    match macros.get(index) {
        Some(Some(macro_)) => with_value(&element, &number(macro_.position)),
        _ => element,
    }
}

/// One buffered `PluginParameterSettings`: mapped to its macro, or unmapped.
fn parameter_settings(
    events: Vec<Event<'static>>,
    macros: &[Option<Macro>],
    seen: &mut Seen,
) -> Vec<Event<'static>> {
    // The setting's own children: depth 1 inside it.
    let mut depth = 0;
    let mut id = None;
    for event in &events {
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            Event::Empty(element) if depth == 1 && element.name().as_ref() == "Id" => {
                id = attribute(element, "Value").and_then(|value| value.trim().parse::<u32>().ok());
            }
            _ => {}
        }
    }
    let mapped = id.and_then(|id| {
        macros.iter().enumerate().find_map(|(index, macro_)| {
            macro_
                .as_ref()
                .filter(|m| m.param_id == id)
                .map(|m| (index, m))
        })
    });
    if let Some((_, macro_)) = mapped {
        seen.mapped.insert(macro_.param_id);
    }
    let mut out = Vec::with_capacity(events.len() + 4);
    let mut depth = 0;
    let mut in_range = false;
    for event in events {
        match event {
            Event::Start(element) => {
                depth += 1;
                let name = element.name().as_ref().to_string();
                in_range = depth == 2 && name == "MidiControllerRange";
                out.push(Event::Start(element));
            }
            Event::End(element) => {
                depth -= 1;
                in_range = in_range && depth >= 2;
                out.push(Event::End(element));
            }
            Event::Empty(element)
                if depth == 1 && element.name().as_ref() == "MacroControlIndex" =>
            {
                let index = mapped.map_or(-1, |(index, _)| index as i64);
                out.push(Event::Empty(with_value(&element, &index.to_string())));
            }
            Event::Empty(element)
                if depth == 1 && element.name().as_ref() == "MidiControllerRange" =>
            {
                // Live writes an unmapped parameter's range empty; a mapped one holds Min and Max.
                match mapped {
                    Some((_, macro_)) => {
                        out.push(Event::Start(BytesStart::new("MidiControllerRange")));
                        for (name, value) in [("Min", macro_.range.0), ("Max", macro_.range.1)] {
                            let mut bound = BytesStart::new(name);
                            bound.push_attribute(("Value", number(value).as_str()));
                            out.push(Event::Empty(bound.into_owned()));
                        }
                        out.push(Event::End(BytesEnd::new("MidiControllerRange")));
                    }
                    None => out.push(Event::Empty(element)),
                }
            }
            Event::Empty(element) if in_range && depth == 2 => {
                let name = element.name().as_ref().to_string();
                let value = mapped.and_then(|(_, macro_)| match name.as_str() {
                    "Min" => Some(macro_.range.0),
                    "Max" => Some(macro_.range.1),
                    _ => None,
                });
                out.push(Event::Empty(match value {
                    Some(value) => with_value(&element, &number(value)),
                    None => element,
                }));
            }
            other => out.push(other),
        }
    }
    out
}

/// Refuses a template that isn't Live's, or that lacked something a preset needed.
fn check(
    seen: &Seen,
    macros: &[Option<Macro>],
    kind: TemplateKind,
    templates: Templates,
) -> std::result::Result<(), String> {
    let creator = seen.creator.as_deref().unwrap_or_default();
    let accepted = creator.starts_with(LIVE_CREATOR)
        || (templates == Templates::AllowTestFixture && creator.starts_with(FIXTURE_CREATOR));
    if !accepted {
        return Err(format!(
            "not a file Live saved (its root's Creator is {creator:?}, not \"Ableton Live ...\"); \
             save the template in Live"
        ));
    }
    if seen.processor_states != 1 {
        return Err(format!(
            "needs exactly one ProcessorState (the plugin's VST3 state), found {}; save the \
             template with the VST3 plugin in it",
            seen.processor_states
        ));
    }
    if kind == TemplateKind::Device {
        return Ok(());
    }
    let mut missing = Vec::new();
    for (index, macro_) in macros.iter().enumerate() {
        let Some(macro_) = macro_ else { continue };
        if !seen.names.contains(&index) {
            missing.push(format!("MacroDisplayNames.{index}"));
        }
        if !seen.manuals.contains(&index) {
            missing.push(format!("MacroControls.{index}/Manual"));
        }
        if !seen.mapped.contains(&macro_.param_id) {
            missing.push(format!(
                "a PluginParameterSettings with Id {} ({}): click the parameter in the plugin's \
                 Configure mode before saving",
                macro_.param_id, macro_.label
            ));
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the Rack template lacks what the macros need: {}",
            missing.join(", ")
        ))
    }
}
