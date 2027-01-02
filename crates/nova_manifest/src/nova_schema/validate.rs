//! Validation of a parsed `plugin.toml`: one function per section, each naming the key
//! at fault as plugin.toml spells it.

use super::*;
use crate::text::{check_name, check_reverse_dns, check_text};

/// An error about one `[[param]]`.
fn in_param(param: &ParamDecl, reason: impl std::fmt::Display) -> crate::Error {
    invalid(format_args!("param {:?}", param.key), reason)
}

impl NovaManifest {
    pub(super) fn validate(&self) -> Result<()> {
        self.validate_identity()?;
        self.validate_groups()?;
        self.validate_ids()?;
        self.validate_params()?;
        // Each parameter's numbers, and that no two end up with one host ID.
        self.resolved_params()?;
        self.validate_signals()?;
        self.validate_remote_pages()?;
        self.validate_presets_section()?;
        self.audio
            .io_config_specs(self.plugin.kind == PluginKind::Effect)?;
        crate::lv2::variants(self)?;
        self.validate_midi()?;
        self.validate_buses()?;
        self.validate_ui()?;
        self.resources.validate()?;
        if let Some(version) = &self.build.macos_minimum {
            check_macos_version("build.macos_minimum", version)?;
        }
        if let Some(file) = &self.build.macos_info_plist {
            crate::file_name::check("build.macos_info_plist", file)?;
            if !file.to_ascii_lowercase().ends_with(".plist") {
                return Err(invalid(
                    "build.macos_info_plist",
                    format_args!("{file:?} must be a .plist file"),
                ));
            }
        }
        for entitlement in &self.build.macos_entitlements {
            // Reverse-DNS keys: `com.apple.security.device.camera`.
            let key = !entitlement.is_empty()
                && entitlement
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
            if !key {
                return Err(invalid(
                    "build.macos_entitlements",
                    format_args!("{entitlement:?} isn't an entitlement key"),
                ));
            }
        }
        if self.state.version == 0 {
            return Err(invalid("state.version", "starts at 1"));
        }
        Ok(())
    }

    /// `[plugin]` identity: the ID is the CLAP ID and the macOS bundle identifier, and the
    /// name and the files it lists become file names.
    fn validate_identity(&self) -> Result<()> {
        let plugin = &self.plugin;
        check_reverse_dns("plugin.id", &plugin.id)?;
        crate::file_name::check("plugin.name", &plugin.name)?;
        check_name("plugin.vendor", &plugin.vendor)?;
        // Each goes into the formats' descriptors and the bundles' Info.plist.
        for (key, text) in [
            ("plugin.description", Some(&plugin.description)),
            ("plugin.url", Some(&plugin.url)),
            ("plugin.manual_url", plugin.manual_url.as_ref()),
            ("plugin.support_url", plugin.support_url.as_ref()),
            ("plugin.copyright", plugin.copyright.as_ref()),
        ] {
            if let Some(text) = text {
                check_text(key, text)?;
            }
        }
        let formats = &self.plugin.formats;
        if formats.is_empty() {
            return Err(invalid("plugin.formats", "must not be empty"));
        }
        if let Some(twice) = formats
            .iter()
            .enumerate()
            .find_map(|(index, format)| formats[..index].contains(format).then_some(format))
        {
            return Err(invalid(
                "plugin.formats",
                format_args!("lists {} twice", twice.display()),
            ));
        }
        // Files next to plugin.toml, copied into the bundles under the same name.
        for (key, file) in [
            ("plugin.aax_page_table", &self.plugin.aax_page_table),
            ("plugin.vst3_snapshot", &self.plugin.vst3_snapshot),
            ("plugin.icon", &self.plugin.icon),
        ] {
            if let Some(file) = file {
                crate::file_name::check(key, file)?;
            }
        }
        for (key, file) in [
            ("plugin.vst3_snapshot", &self.plugin.vst3_snapshot),
            ("plugin.icon", &self.plugin.icon),
        ] {
            if let Some(file) = file
                && !file.to_ascii_lowercase().ends_with(".png")
            {
                return Err(invalid(key, format_args!("{file:?} must be a PNG")));
            }
        }
        Ok(())
    }

    fn validate_groups(&self) -> Result<()> {
        let in_group = |group: &GroupDecl, reason: std::fmt::Arguments<'_>| {
            invalid(format_args!("group {:?}", group.key), reason)
        };
        let mut keys = HashSet::new();
        for group in &self.groups {
            if !keys.insert(group.key.as_str()) {
                return Err(in_group(group, format_args!("duplicate key")));
            }
            check_text(format_args!("group {:?} name", group.key), &group.name)?;
            // A group's host path joins the names with '/' (`group_path`), and CLAP module
            // paths and VST3 units split on it: a '/' inside a name would add a level.
            if group.name.contains('/') {
                return Err(in_group(
                    group,
                    format_args!(
                        "name {:?} must not contain '/' (nest groups with `parent`)",
                        group.name
                    ),
                ));
            }
        }
        for group in &self.groups {
            let mut seen = HashSet::from([group.key.as_str()]);
            let mut parent = group.parent.as_deref();
            while let Some(key) = parent {
                let Some(next) = self.groups.iter().find(|candidate| candidate.key == key) else {
                    return Err(in_group(group, format_args!("unknown parent {key:?}")));
                };
                if !seen.insert(key) {
                    return Err(in_group(group, format_args!("parents form a cycle")));
                }
                parent = next.parent.as_deref();
            }
        }
        Ok(())
    }

    /// `[ids]`: the codes and IDs each format needs, in the shape it needs them.
    fn validate_ids(&self) -> Result<()> {
        let ids = &self.ids;
        let required = |value: &Option<String>, key: &str| -> Result<String> {
            value
                .clone()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| invalid(format_args!("ids.{key}"), "is required"))
        };
        let four =
            |value: &str, key: &str| crate::check_four_ascii(format_args!("ids.{key}"), value);
        crate::check_au_manufacturer(
            "ids.au_manufacturer",
            &required(&ids.au_manufacturer, "au_manufacturer")?,
        )?;
        four(&required(&ids.au_subtype, "au_subtype")?, "au_subtype")?;
        let component = required(&ids.vst3_component, "vst3_component")?;
        if crate::vst3_component_id_bytes(&component).is_err() {
            return Err(invalid(
                "ids.vst3_component",
                format_args!("must be a UUID (got {component:?})"),
            ));
        }
        for old in &ids.vst3_replaces {
            if crate::vst3_class_id(old).is_err() {
                return Err(invalid(
                    "ids.vst3_replaces",
                    format_args!("{old:?} isn't a VST3 class ID (32 hex digits)"),
                ));
            }
        }
        if self.plugin.formats.contains(&PluginFormat::Aax) {
            four(
                &required(&ids.aax_manufacturer, "aax_manufacturer")?,
                "aax_manufacturer",
            )?;
            four(&required(&ids.aax_product, "aax_product")?, "aax_product")?;
            if ids.aax_plugin_ids.is_empty() {
                return Err(invalid(
                    "ids.aax_plugin_ids",
                    "is required when formats lists aax ({ mono = \"…\", stereo = \"…\" })",
                ));
            }
        }
        let mut seen = HashSet::new();
        for (layout, id) in &ids.aax_plugin_ids {
            self.aax_stem(layout)?;
            four(id, &format!("aax_plugin_ids.{layout}"))?;
            if !seen.insert(id.as_str()) {
                return Err(invalid(
                    "ids.aax_plugin_ids",
                    format_args!("{id:?} is used twice"),
                ));
            }
        }
        Ok(())
    }

    /// The AAX stem an `ids.aax_plugin_ids` key names, as (input, output) layout names
    /// (input `"none"` for instruments). A key is a main-bus layout from `[audio]`, used on
    /// both sides (effects) or as the output (instruments), or `"in->out"` for an
    /// `[audio] configs` entry whose input and output differ. Note effects have no audio:
    /// their stem passes the track's audio through, so they load on tracks of that width.
    /// clap-wrapper passes mono or stereo through; Nova's own AAX backend any layout.
    pub(super) fn aax_stem(&self, key: &str) -> Result<(String, String)> {
        let unknown = |why: String| invalid("ids.aax_plugin_ids", format_args!("{key:?} {why}"));
        let (input, output) = match key.split_once("->") {
            Some((input, output)) => (Some(input), output),
            None => (None, key),
        };
        for name in input.into_iter().chain([output]) {
            if crate::aax::aax_stem_format_name(name).is_none() {
                return Err(unknown(format!(
                    "isn't a layout AAX has (one of {}, or \"in->out\")",
                    crate::aax::aax_layout_names()
                )));
            }
        }
        match self.plugin.kind {
            PluginKind::NoteEffect => {
                let native = self.build.backends.aax == crate::Backend::Native;
                if input.is_some() {
                    return Err(unknown(
                        "names an input: a note effect's AAX stem passes one layout through".into(),
                    ));
                }
                if !native && !matches!(output, "mono" | "stereo") {
                    return Err(unknown(
                        "must be mono or stereo with the wrapper AAX backend; Nova's own (backends = { aax = \"native\" }) passes any layout through"
                            .into(),
                    ));
                }
                Ok((output.to_string(), output.to_string()))
            }
            PluginKind::Instrument => {
                if input.is_some() {
                    return Err(unknown("names an input, but instruments have none".into()));
                }
                let configs = self.audio.io_config_specs(false)?;
                if !configs.iter().any(|(_, out)| out.name == output) {
                    return Err(unknown("isn't one of the [audio] output layouts".into()));
                }
                Ok(("none".to_string(), output.to_string()))
            }
            PluginKind::Effect => {
                let input = input.unwrap_or(output);
                let configs = self.audio.io_config_specs(true)?;
                if !configs
                    .iter()
                    .any(|(i, o)| i.is_some_and(|i| i.name == input) && o.name == output)
                {
                    return Err(unknown(format!(
                        "isn't an [audio] configuration ({input} in, {output} out)"
                    )));
                }
                Ok((input.to_string(), output.to_string()))
            }
        }
    }

    /// `[audio] bus_configs` resolved to (name, input bus count, output bus count); one
    /// entry with every bus when none are declared.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`](crate::Error::Invalid) when a set's name is empty or used twice,
    /// a set asks for more input or output buses than `[[bus]]` declares, or two sets have
    /// the same bus counts.
    pub fn bus_config_specs(&self) -> Result<Vec<(String, u32, u32)>> {
        let count = |direction| {
            self.buses
                .iter()
                .filter(|bus| bus.direction == direction)
                .count() as u32
        };
        let (all_inputs, all_outputs) = (count(BusDirection::Input), count(BusDirection::Output));
        if self.audio.bus_configs.is_empty() {
            return Ok(vec![("Default".into(), all_inputs, all_outputs)]);
        }
        let mut names = HashSet::new();
        let mut counts = HashSet::new();
        let mut specs = Vec::new();
        for config in &self.audio.bus_configs {
            let name = config.name.trim();
            if name.is_empty() || !names.insert(name.to_string()) {
                return Err(invalid(
                    "[audio] bus_configs",
                    format_args!("{:?} is empty or used twice", config.name),
                ));
            }
            let inputs = config.inputs.unwrap_or(all_inputs);
            let outputs = config.outputs.unwrap_or(all_outputs);
            if inputs > all_inputs || outputs > all_outputs {
                return Err(invalid(
                    format_args!("[audio] bus_configs {name:?}"),
                    format_args!(
                        "asks for {inputs} input and {outputs} output buses; plugin.toml declares {all_inputs} and {all_outputs}"
                    ),
                ));
            }
            if !counts.insert((inputs, outputs)) {
                return Err(invalid(
                    format_args!("[audio] bus_configs {name:?}"),
                    "another entry has the same bus counts",
                ));
            }
            specs.push((name.to_string(), inputs, outputs));
        }
        Ok(specs)
    }

    /// `[[param]]`: keys and the fields that refer to other parts of the file. Each
    /// parameter's own numbers, and host IDs, are checked by resolving it.
    fn validate_params(&self) -> Result<()> {
        let mut keys = HashSet::new();
        let mut roles = HashSet::new();
        let mut old_ids = HashSet::new();
        for param in &self.params {
            if !valid_key(&param.key) {
                return Err(in_param(
                    param,
                    "keys are lowercase letters, digits, '_', '.', '-', starting with a letter",
                ));
            }
            if param.key == BYPASS_KEY {
                return Err(in_param(param, "is added automatically; don't declare it"));
            }
            if !keys.insert(param.key.as_str()) {
                return Err(in_param(param, "duplicate key"));
            }
            // VST3 IRemapParamID: old IDs only mean something for a plugin
            // that replaces another, and each old ID moves to one parameter.
            if !param.vst3_old_ids.is_empty() && self.ids.vst3_replaces.is_empty() {
                return Err(in_param(
                    param,
                    "vst3_old_ids needs the plugins it replaces in ids.vst3_replaces",
                ));
            }
            for old in &param.vst3_old_ids {
                if !old_ids.insert(*old) {
                    return Err(in_param(
                        param,
                        format_args!("vst3_old_ids {old} is already another param's old ID"),
                    ));
                }
            }
            validate_choice_keys(param)?;
            validate_param_text(param)?;
            if param.reversed && param.readonly {
                return Err(in_param(
                    param,
                    "a read-only output can't be reversed (hosts only show it)",
                ));
            }
            if param.readonly && param.polyphonic {
                return Err(in_param(param, "a read-only output can't be modulated"));
            }
            self.validate_meter(param)?;
            if let Some(role) = &param.role {
                if nova_params::ParamRole::from_name(role).is_none() {
                    let known = nova_params::ParamRole::ALL
                        .iter()
                        .map(|role| role.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(in_param(param, format_args!("role must be one of {known}")));
                }
                if !roles.insert(role.as_str()) {
                    return Err(in_param(
                        param,
                        format_args!("another param already has role {role:?}"),
                    ));
                }
            }
            if !param.group.is_empty() && !self.groups.iter().any(|g| g.key == param.group) {
                return Err(in_param(
                    param,
                    format_args!("unknown group {:?}", param.group),
                ));
            }
        }
        Ok(())
    }

    /// A parameter's `meter`: a host meter shows a read-only number.
    fn validate_meter(&self, param: &ParamDecl) -> Result<()> {
        let Some(meter) = &param.meter else {
            return Ok(());
        };
        if crate::aax::aax_meter_type(meter).is_err() {
            return Err(in_param(
                param,
                format_args!(
                    "meter {meter:?} isn't a meter type (one of {})",
                    crate::aax::meter_kind_names()
                ),
            ));
        }
        if !param.readonly {
            return Err(in_param(
                param,
                "meter needs readonly = true (a meter shows an output the DSP writes)",
            ));
        }
        if matches!(param.kind, ParamKindDecl::Bool | ParamKindDecl::Choice) {
            return Err(in_param(param, "meter applies to float and int params"));
        }
        let resolved = self.resolve_param(param)?;
        if (meter == "gain-reduction" || meter == "expander-gain-reduction")
            && resolved.default != resolved.min
            && resolved.default != resolved.max
        {
            return Err(in_param(
                param,
                "a gain-reduction meter's default means no reduction, so it must be one end of the range",
            ));
        }
        Ok(())
    }

    fn validate_signals(&self) -> Result<()> {
        let mut keys = HashSet::new();
        for signal in &self.signals {
            let in_signal = |reason: std::fmt::Arguments<'_>| {
                invalid(format_args!("signal {:?}", signal.key), reason)
            };
            if !valid_key(&signal.key) {
                return Err(in_signal(format_args!("invalid key")));
            }
            if !keys.insert(signal.key.as_str()) {
                return Err(in_signal(format_args!("duplicate key")));
            }
            if !matches!(signal.source(), "input" | "output")
                && signal.kind != SignalKindDecl::Notes
            {
                return Err(in_signal(format_args!("source must be input or output")));
            }
            if signal.kind == SignalKindDecl::Notes && !self.midi_input() {
                return Err(in_signal(format_args!(
                    "notes signals need a note input (kind = \"instrument\" or [midi] input = true)"
                )));
            }
            if signal.kind == SignalKindDecl::Fft
                && !(MIN_FFT_BINS..=MAX_SIGNAL_SIZE).contains(&signal.size())
            {
                return Err(in_signal(format_args!(
                    "bins must be {MIN_FFT_BINS}..={MAX_SIGNAL_SIZE}"
                )));
            }
            if signal.kind == SignalKindDecl::Waveform
                && !(1..=MAX_SIGNAL_SIZE).contains(&signal.size())
            {
                return Err(in_signal(format_args!(
                    "points must be 1..={MAX_SIGNAL_SIZE}"
                )));
            }
        }
        Ok(())
    }

    /// `[midi]`, `[[midi_map]]`, `[[keyswitch]]` and `[[note_name]]`: all but note names
    /// need a note input, and each kind of plugin has ports it can't switch off.
    fn validate_midi(&self) -> Result<()> {
        let note_input = self.midi_input();
        if self.midi.mpe && !note_input {
            return Err(invalid("[midi] mpe", "needs a note input"));
        }
        if let Some(channels) = self.midi.channels {
            if !(1..=16).contains(&channels) {
                return Err(invalid(
                    format_args!("[midi] channels = {channels}"),
                    "must be 1 to 16",
                ));
            }
            if !note_input {
                return Err(invalid("[midi] channels", "needs a note input"));
            }
        }
        if self.midi.learn && !note_input {
            return Err(invalid("[midi] learn", "needs a note input"));
        }
        if self.plugin.kind == PluginKind::Instrument && self.midi.input == Some(false) {
            return Err(invalid("[midi] input = false", "instruments take notes"));
        }
        if self.plugin.kind == PluginKind::NoteEffect
            && (self.midi.input == Some(false) || self.midi.output == Some(false))
        {
            return Err(invalid("[midi]", "note effects need input and output"));
        }
        self.validate_midi_maps()?;
        for switch in &self.keyswitches {
            if !note_input {
                return Err(invalid("keyswitch", "needs a note input"));
            }
            let max = switch.key_max.unwrap_or(switch.key);
            if switch.key > 127 || max > 127 || max < switch.key {
                return Err(invalid(
                    format_args!("keyswitch {:?}", switch.name),
                    "key and key_max must be 0..=127, key_max not below key",
                ));
            }
            check_name(
                format_args!("keyswitch on key {} name", switch.key),
                &switch.name,
            )?;
            if let Some(short) = &switch.short_name {
                let key = format!("keyswitch {:?} short_name", switch.name);
                check_name(&key, short)?;
                if short.chars().count() > KEYSWITCH_SHORT_NAME_MAX {
                    return Err(invalid(
                        &key,
                        format_args!(
                            "{short:?} must be at most {KEYSWITCH_SHORT_NAME_MAX} characters"
                        ),
                    ));
                }
            }
        }
        let mut named_keys = HashSet::new();
        for note in &self.note_names {
            if note.key > 127 || note.channel.is_some_and(|channel| channel > 15) {
                return Err(invalid(
                    format_args!("note_name {:?}", note.name),
                    "key must be 0..=127 and channel 0..=15",
                ));
            }
            check_name(
                format_args!("note_name on key {} name", note.key),
                &note.name,
            )?;
            if !named_keys.insert((note.key, note.channel)) {
                return Err(invalid(
                    "note_name",
                    format_args!("key {} is named twice for the same channel", note.key),
                ));
            }
        }
        Ok(())
    }

    fn validate_midi_maps(&self) -> Result<()> {
        let mut mapped = HashSet::new();
        for map in &self.midi_maps {
            let in_map = |reason: std::fmt::Arguments<'_>| {
                invalid(format_args!("midi_map {:?}", map.param), reason)
            };
            if !self.midi_input() {
                return Err(invalid("midi_map", "needs a note input"));
            }
            let Some(controller) = MidiControllerDecl::parse(&map.controller) else {
                return Err(in_map(format_args!(
                    "controller {:?} must be cc0..cc127, pitch-bend, channel-pressure, \
                     registered-B-I or assignable-B-I (B, I 0..=127)",
                    map.controller
                )));
            };
            if map.channel.is_some_and(|channel| channel > 15) {
                return Err(in_map(format_args!("channel must be 0..=15")));
            }
            let Some(param) = self.params.iter().find(|param| param.key == map.param) else {
                return Err(invalid(
                    "midi_map",
                    format_args!("unknown parameter {:?}", map.param),
                ));
            };
            if param.readonly || param.meter.is_some() {
                return Err(in_map(format_args!(
                    "an output parameter can't be moved by MIDI"
                )));
            }
            if !mapped.insert((controller, map.channel)) {
                return Err(invalid(
                    "midi_map",
                    format_args!(
                        "{} on {} is mapped twice",
                        map.controller,
                        map.channel
                            .map_or("every channel".to_string(), |c| format!("channel {c}"))
                    ),
                ));
            }
        }
        Ok(())
    }

    fn validate_buses(&self) -> Result<()> {
        for direction in [BusDirection::Input, BusDirection::Output] {
            if self
                .buses
                .iter()
                .filter(|bus| bus.direction == direction)
                .count()
                > MAX_AUX_BUSES
            {
                return Err(invalid(
                    "bus",
                    format_args!("at most {MAX_AUX_BUSES} extra buses per direction"),
                ));
            }
        }
        let mut keys = HashSet::new();
        for bus in &self.buses {
            let in_bus = |reason: &str| invalid(format_args!("bus {:?}", bus.key), reason);
            if !valid_key(&bus.key) || !keys.insert(bus.key.as_str()) {
                return Err(in_bus("invalid or duplicate key"));
            }
            check_text(format_args!("bus {:?} name", bus.key), &bus.name)?;
            bus.layout_spec()?;
            if self.plugin.kind == PluginKind::NoteEffect {
                return Err(in_bus("note effects have no audio"));
            }
        }
        self.bus_config_specs()?;
        Ok(())
    }

    /// `[ui]`: `min_size <= size <= max_size` in each dimension, a readable background
    /// colour, and origins that are exactly origins.
    fn validate_ui(&self) -> Result<()> {
        self.ui.background_rgb()?;
        let [width, height] = self.ui.size;
        if width < 100 || height < 100 {
            return Err(invalid("ui.size", "must be at least 100 × 100"));
        }
        let [min_w, min_h] = self.ui.min_size();
        let [max_w, max_h] = self.ui.max_size();
        if min_w == 0 || min_h == 0 {
            return Err(invalid("ui.min_size", "must be at least 1 × 1"));
        }
        if min_w > width || min_h > height {
            return Err(invalid(
                "ui.min_size",
                format_args!("{min_w} × {min_h} is larger than ui.size {width} × {height}"),
            ));
        }
        if width > max_w || height > max_h {
            return Err(invalid(
                "ui.size",
                format_args!("{width} × {height} is larger than ui.max_size {max_w} × {max_h}"),
            ));
        }
        for origin in &self.ui.allowed_origins {
            // The list is written into the page's `connect-src`, so each entry must be an
            // origin and nothing more.
            if origin_host(origin).is_none() {
                return Err(invalid(
                    "ui.allowed_origins",
                    format_args!(
                        "{origin:?} must be one origin, http(s)://host or http(s)://host:port (no path, no wildcard)"
                    ),
                ));
            }
        }
        for (key, origins) in [
            ("ui.network.connect", &self.ui.network.connect),
            ("ui.network.images", &self.ui.network.images),
        ] {
            for origin in origins {
                if !is_exact_origin(origin) {
                    return Err(invalid(
                        key,
                        format_args!(
                            "{origin:?} must be one origin, https://host or https://host:port (no path, no wildcard)"
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// A parameter's text: the name, unit, value labels and choices hosts show, and the
/// short name narrow displays use.
fn validate_param_text(param: &ParamDecl) -> Result<()> {
    let key = |field: &str| format!("param {:?} {field}", param.key);
    if let Some(name) = &param.name {
        check_text(key("name"), name)?;
    }
    check_text(key("unit"), &param.unit)?;
    for choice in &param.choices {
        check_text(key("choices"), choice)?;
    }
    for label in param.labels.values() {
        check_text(key("labels"), label)?;
    }
    if let Some(short) = &param.short_name {
        check_text(key("short_name"), short)?;
        if short.trim().is_empty() || short.chars().count() > PARAM_SHORT_NAME_MAX {
            return Err(in_param(
                param,
                format_args!("short_name must be 1 to {PARAM_SHORT_NAME_MAX} characters"),
            ));
        }
    }
    Ok(())
}

/// `choice_keys`: one stable key per choice, each different.
fn validate_choice_keys(param: &ParamDecl) -> Result<()> {
    if param.choice_keys.is_empty() {
        return Ok(());
    }
    if param.kind != ParamKindDecl::Choice || param.choice_keys.len() != param.choices.len() {
        return Err(in_param(
            param,
            "choice_keys needs one key per choice of a choice param",
        ));
    }
    let mut seen = HashSet::new();
    for choice in &param.choice_keys {
        if choice.trim().is_empty() || !seen.insert(choice.as_str()) {
            return Err(in_param(
                param,
                format_args!("choice_keys must be unique and not empty ({choice:?})"),
            ));
        }
    }
    Ok(())
}

/// `https://host[:port]` (or `http://localhost[:port]`, `http://127.0.0.1[:port]` for a
/// local server): one origin, nothing that widens to more than it names.
fn is_exact_origin(origin: &str) -> bool {
    origin_host(origin)
        .is_some_and(|(secure, host)| secure || host == "localhost" || host == "127.0.0.1")
}

/// Whether `origin` is `https`, and its host, when it is exactly `http(s)://host[:port]`:
/// no path, wildcard, whitespace or anything else a content security policy would read as
/// more than that one origin.
fn origin_host(origin: &str) -> Option<(bool, &str)> {
    let (secure, rest) = if let Some(rest) = origin.strip_prefix("https://") {
        (true, rest)
    } else {
        (false, origin.strip_prefix("http://")?)
    };
    let (host, port) = match rest.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (rest, None),
    };
    let port_ok = port.is_none_or(|port| {
        !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit())
    });
    let host_ok = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    (host_ok && port_ok).then_some((secure, host))
}

/// A macOS version as a deployment target takes it: `12`, `12.0` or `13.5.1`, 11 or later
/// (the oldest Rust builds Apple silicon code for).
fn check_macos_version(key: &str, version: &str) -> Result<()> {
    let parts: Vec<&str> = version.split('.').collect();
    let numeric = parts.len() <= 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    let major = parts.first().and_then(|major| major.parse::<u32>().ok());
    match major {
        Some(major) if numeric && major >= 11 => Ok(()),
        _ => Err(invalid(
            key,
            format_args!("{version:?} must be a macOS version, 11 or later, such as \"12.0\""),
        )),
    }
}

#[cfg(test)]
mod network_tests {
    use super::{is_exact_origin, origin_host};

    #[test]
    fn an_allowed_origin_is_one_origin_over_http_or_https() {
        assert_eq!(
            origin_host("https://api.example.com:8443"),
            Some((true, "api.example.com"))
        );
        assert_eq!(
            origin_host("http://example.com"),
            Some((false, "example.com"))
        );
        for bad in [
            "https://a.com; script-src *",
            "https://a.com https://b.com",
            "https://*.example.com",
            "https://example.com/path",
            "ftp://example.com",
            "https://",
        ] {
            assert_eq!(origin_host(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_exact_origins_open_the_network() {
        for good in [
            "https://api.example.com",
            "https://cdn.example.com:8443",
            "http://localhost:5173",
            "http://127.0.0.1",
        ] {
            assert!(is_exact_origin(good), "{good}");
        }
        for bad in [
            "https://*.example.com",
            "https://example.com/path",
            "http://example.com",
            "example.com",
            "https://",
            "https://a.com:",
            "*",
            "https://a.com:99999x",
            "data:",
        ] {
            assert!(!is_exact_origin(bad), "{bad}");
        }
    }
}

#[cfg(test)]
mod macos_version_tests {
    use super::check_macos_version;

    #[test]
    fn a_minimum_macos_is_a_version_from_11_on() {
        for good in ["11", "12.0", "13.5.1", "26.0"] {
            assert!(check_macos_version("k", good).is_ok(), "{good}");
        }
        for bad in ["10.15", "", "12.", "12.x", "v12", "12.0.0.1", " 12"] {
            assert!(check_macos_version("k", bad).is_err(), "{bad}");
        }
    }
}
