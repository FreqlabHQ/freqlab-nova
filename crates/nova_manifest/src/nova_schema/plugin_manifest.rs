//! Conversion from `plugin.toml` to [`PluginManifest`].

use super::*;

impl NovaManifest {
    /// The host-visible metadata, for descriptor generation and wrapper builds.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`](crate::Error::Invalid) when `[ids]` lacks `au_manufacturer`,
    /// `au_subtype` or `vst3_component`, an `aax_plugin_ids` key isn't a stem the `[audio]`
    /// layouts allow, a bus or meter parameter doesn't resolve, or the result fails
    /// [`PluginManifest::validate`]. A manifest that came from [`Self::parse`] unchanged has
    /// already passed the checks this repeats.
    pub fn to_plugin_manifest(&self) -> Result<PluginManifest> {
        let plugin = &self.plugin;
        let ids = &self.ids;
        let instrument = plugin.kind == PluginKind::Instrument;
        let required = |value: &Option<String>, name: &str| {
            value
                .clone()
                .ok_or_else(|| invalid(format_args!("ids.{name}"), "is required"))
        };
        let wants = |format| plugin.formats.contains(&format);
        let note_effect = plugin.kind == PluginKind::NoteEffect;
        let mut clap_features: Vec<String> = if instrument {
            vec!["instrument".into(), "synthesizer".into(), "stereo".into()]
        } else if note_effect {
            vec!["note-effect".into()]
        } else {
            vec!["audio-effect".into(), "stereo".into()]
        };
        for feature in &plugin.clap_features {
            if !clap_features.contains(feature) {
                clap_features.push(feature.clone());
            }
        }
        let aax_stem_configs = if wants(PluginFormat::Aax) {
            let mut configs = Vec::new();
            for (key, plugin_id) in &ids.aax_plugin_ids {
                let (input, output) = self.aax_stem(key)?;
                let name = match key.as_str() {
                    "mono" => "Mono".to_string(),
                    "stereo" => "Stereo".to_string(),
                    other => other.to_string(),
                };
                configs.push(AaxStemConfig {
                    name,
                    input,
                    output,
                    plugin_id: plugin_id.clone(),
                });
            }
            configs
        } else {
            Vec::new()
        };
        // AAX gets one (mono) side-chain input, fed to the first extra input bus. Effects
        // only: Pro Tools gives the side-chain's channel as an index into the inputs where
        // 0 means "not connected", so a plugin with no main input (an instrument) couldn't
        // tell its side-chain from none.
        let aax_sidechain = plugin.kind == PluginKind::Effect
            && self
                .buses
                .iter()
                .any(|bus| bus.direction == BusDirection::Input);
        let main_channels: Vec<(u32, u32)> = self
            .audio
            .io_config_specs(plugin.kind == PluginKind::Effect)?
            .into_iter()
            .map(|(input, output)| (input.map_or(0, |spec| spec.channels), output.channels))
            .collect();
        // An AU's first input element is the first input bus when there is no main input.
        let first_input_bus = self
            .buses
            .iter()
            .find(|bus| bus.direction == BusDirection::Input)
            .map(|bus| bus.layout_spec().map(|layout| layout.channels))
            .transpose()?;
        let au_channels = main_channels
            .iter()
            .map(|&(input, output)| match first_input_bus {
                Some(channels) if input == 0 => (channels, output),
                _ => (input, output),
            })
            .collect();
        // Extra output buses become AAX aux output stems. The wrapper feeds aux output k
        // from the k-th extra output bus, and Pro Tools has mono and stereo aux outputs
        // only, so the list stops at the first wider bus: the buses from there on write
        // where nothing reads.
        let mut aax_aux_outputs = Vec::new();
        for bus in self
            .buses
            .iter()
            .filter(|bus| bus.direction == BusDirection::Output)
            .take(15)
        {
            let Some(format) = crate::aax::aax_aux_stem_format(bus.layout_spec()?.channels) else {
                break;
            };
            aax_aux_outputs.push(crate::AaxAuxOutput {
                name: bus.name.clone(),
                format,
            });
        }
        let mut aax_meters = Vec::new();
        for param in &self.params {
            if let Some(kind) = &param.meter {
                let resolved = self.resolve_param(param)?;
                aax_meters.push(crate::AaxMeterConfig {
                    param_id: resolved.id,
                    kind: kind.clone(),
                    name: resolved.name,
                });
            }
        }
        // No url means none (empty in the descriptors), never a placeholder.
        let homepage = plugin.url.clone();
        let manifest = PluginManifest {
            package: self.package.clone(),
            company_name: plugin.vendor.clone(),
            auv2_manufacturer_code: required(&ids.au_manufacturer, "au_manufacturer")?,
            aax_manufacturer_id: ids.aax_manufacturer.clone(),
            bundle_name: plugin.name.clone(),
            lv2_bundle_name: self
                .build
                .lv2_bundle
                .clone()
                .unwrap_or_else(|| crate::lv2::slug(&plugin.name)),
            bundle_identifier: plugin.id.clone(),
            homepage_url: homepage.clone(),
            manual_url: plugin
                .manual_url
                .clone()
                .unwrap_or_else(|| homepage.clone()),
            support_url: plugin
                .support_url
                .clone()
                .unwrap_or_else(|| homepage.clone()),
            description: if plugin.description.is_empty() {
                plugin.name.clone()
            } else {
                plugin.description.clone()
            },
            copyright: plugin
                .copyright
                .clone()
                .unwrap_or_else(|| format!("Copyright {}", plugin.vendor)),
            formats: plugin
                .formats
                .iter()
                .map(|format| PluginFormatDefinition {
                    format: *format,
                    distribution: if plugin.development_only.contains(format) {
                        FormatDistribution::DevelopmentOnly
                    } else {
                        FormatDistribution::Public
                    },
                })
                .collect(),
            backends: self.build.backends,
            windows_runtime: self.build.windows_runtime,
            macos: crate::MacosBuild {
                minimum: self.build.macos_minimum.clone(),
                info_plist: self.build.macos_info_plist.clone(),
                entitlements: self.build.macos_entitlements.clone(),
            },
            ship_standalone: plugin.ship_standalone,
            plugins: vec![PluginProduct {
                plugin_id: plugin.id.clone(),
                plugin_name: plugin.name.clone(),
                clap_features,
                vst3_subcategories: plugin.vst3_subcategories.clone().unwrap_or_else(|| {
                    // VST3 has no MIDI-effect category; clap-wrapper also reports note
                    // effects as Fx so hosts let them sit before an instrument.
                    if instrument { "Instrument|Synth" } else { "Fx" }.to_string()
                }),
                vst3_component_id: required(&ids.vst3_component, "vst3_component")?,
                vst3_replaces: ids.vst3_replaces.clone(),
                lv2_uri: ids
                    .lv2_uri
                    .clone()
                    .unwrap_or_else(|| crate::lv2::derived_uri(&plugin.id)),
                lv2_uri_derived: ids.lv2_uri.is_none(),
                lv2_variants: crate::lv2::variants(self)?,
                standalone_name: format!("{} Standalone", plugin.name),
                standalone_audio_input: plugin
                    .standalone_audio_input
                    .unwrap_or(plugin.kind == PluginKind::Effect),
                // An audio effect that takes notes is a "music effect" in AU terms; Logic
                // only routes MIDI to aumf, not aufx.
                auv2_type: match plugin.kind {
                    PluginKind::Instrument => "aumu",
                    PluginKind::NoteEffect => "aumi",
                    PluginKind::Effect if self.midi_input() => "aumf",
                    PluginKind::Effect => "aufx",
                }
                .to_string(),
                auv2_subtype: required(&ids.au_subtype, "au_subtype")?,
                aax_categories: plugin.aax_categories.clone().or_else(|| {
                    wants(PluginFormat::Aax).then(|| {
                        vec![
                            if instrument {
                                "software-generator"
                            } else {
                                "effect"
                            }
                            .to_string(),
                        ]
                    })
                }),
                aax_product_id: ids.aax_product.clone(),
                aax_stem_configs,
                aax_sidechain,
                aax_meters,
                aax_aux_outputs,
                aax_audiosuite: plugin.aax_audiosuite.unwrap_or(true),
                aax_page_table: plugin.aax_page_table.clone(),
                aax_always_process: plugin.aax_always_process.unwrap_or_else(|| {
                    // Dynamic processing would cut a tail off once the input is silent.
                    let has_tail = |name: &String| matches!(name.as_str(), "reverb" | "delay");
                    plugin.kind == PluginKind::Effect
                        && (plugin.clap_features.iter().any(has_tail)
                            || plugin.aax_categories.iter().flatten().any(has_tail))
                }),
                aax_latency: plugin.aax_latency.unwrap_or(0),
                vst3_snapshot: plugin.vst3_snapshot.clone(),
                icon: plugin.icon.clone(),
                midi_output: self.midi_output(),
                midi_input: self.midi_input(),
                named_keys: !self.note_names.is_empty() || !self.keyswitches.is_empty(),
                output_params: self.params.iter().any(|param| param.readonly),
                main_channels,
                au_channels,
                module: None,
                description: None,
            }],
            resources: self.resources.clone(),
        };
        manifest.validate()?;
        Ok(manifest)
    }
}
