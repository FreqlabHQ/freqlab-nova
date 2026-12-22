//! `[[remote_page]]` and `[presets]`: the page model every DAW projection reads (CLAP
//! remote controls, the native VST3 parameter order, Rack macros, NKS pages), and the
//! factory presets' shared author and tag vocabulary.

use super::*;
use crate::text::check_name;

/// A page of up to eight controls: the one model behind CLAP remote controls, the native
/// VST3 parameter order, Ableton Rack macros and the NKS pages.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemotePageDecl {
    /// Stable key; the page's host ID is its hash. Defaults to the name, so set it before
    /// renaming a released page.
    #[serde(default)]
    pub key: Option<String>,
    /// `name`: the page's name on the controller. Non-empty, no control characters.
    pub name: String,
    /// `section`: a heading hosts group pages under. Empty: none.
    #[serde(default)]
    pub section: String,
    /// At most eight controls, in order; `""` for an empty slot.
    pub params: Vec<RemoteControlDecl>,
}

/// One slot of a [`RemotePageDecl`]: a parameter key, or a table naming the control and
/// the range a macro sweeps.
#[derive(Debug, Clone, Deserialize)]
#[serde(
    untagged,
    expecting = "a parameter key, \"\" or a table { param, label, range }"
)]
pub enum RemoteControlDecl {
    /// A parameter key, with the default label and the whole range; `""` leaves the slot empty.
    Key(String),
    /// A table, to set the control's label or the range a macro sweeps.
    Control(RemoteControlTable),
}

/// The table form of a page slot: `{ param = "cutoff", label = "Filter", range = [200.0,
/// 12000.0] }`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteControlTable {
    /// `param`: the parameter's key. It must be automatable, not read-only and not hidden, and
    /// may be on a page only once.
    pub param: String,
    /// The control's name where it is shown on its own (a Rack macro, an NKS knob);
    /// the parameter's short name, else its name, when absent.
    #[serde(default)]
    pub label: Option<String>,
    /// `[from, to]` in plain values: the part of the range a macro mapped to this control
    /// sweeps. The whole range when absent; `from > to` sweeps it downwards.
    #[serde(default)]
    pub range: Option<[f64; 2]>,
}

impl RemoteControlDecl {
    /// The parameter key, `""` for an empty slot.
    pub fn param(&self) -> &str {
        match self {
            Self::Key(key) => key,
            Self::Control(control) => &control.param,
        }
    }
}

/// `[presets]`: what factory presets share.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetsSection {
    /// The presets' author (MediaBay, NKS); the vendor when absent.
    #[serde(default)]
    pub author: Option<String>,
    /// Tags presets may use besides the MediaBay character vocabulary
    /// ([`crate::mediabay::CHARACTERS`]).
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Controls on one page: CLAP's `CLAP_REMOTE_CONTROLS_COUNT`, and what Push, Komplete
/// Kontrol and Bitwig show at once.
pub const PAGE_SIZE: usize = 8;

/// A `[[remote_page]]` with its controls resolved against the parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPage {
    /// The stable key: `key`, else the name. Unique among the pages.
    pub key: String,
    /// The page's host ID (CLAP `page_id`): the hash of `key`.
    pub id: u32,
    /// The page's name on the controller.
    pub name: String,
    /// The heading the page is grouped under; empty for none.
    pub section: String,
    /// Exactly [`PAGE_SIZE`] slots; `None` is an empty one.
    pub controls: Vec<Option<ResolvedControl>>,
}

/// One control of a page.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedControl {
    /// The parameter's key.
    pub param: String,
    /// The parameter's host ID.
    pub id: u32,
    /// The name shown for the control on its own (a macro, an NKS knob).
    pub label: String,
    /// The plain values a macro sweeps between, `from` to `to`.
    pub range: (f64, f64),
}

impl ResolvedParam {
    /// How the control's travel maps to values (the runtime's own mapping).
    pub fn travel(&self) -> nova_params::Travel<'_> {
        nova_params::Travel {
            kind: match self.kind {
                ParamKindDecl::Float => nova_params::ParamKind::Float,
                ParamKindDecl::Int => nova_params::ParamKind::Int,
                ParamKindDecl::Bool => nova_params::ParamKind::Bool,
                ParamKindDecl::Choice => nova_params::ParamKind::Choice,
            },
            min: self.min,
            max: self.max,
            taper: match self.taper {
                TaperDecl::Linear => nova_params::Taper::Linear,
                TaperDecl::Log => nova_params::Taper::Log,
                TaperDecl::Power => nova_params::Taper::Power,
                TaperDecl::Symmetric => nova_params::Taper::Symmetric,
                TaperDecl::Curve => nova_params::Taper::Curve,
            },
            skew: self.skew,
            curve: &self.curve,
        }
    }

    /// A plain value as the 0..1 value VST3 hosts and Live's macro ranges use: the
    /// taper's position, reversed for `reversed` parameters. Stepped parameters map
    /// linearly (VST3 `stepCount`).
    pub fn host_normalized(&self, plain: f64) -> f64 {
        let position = self.travel().normalize(plain.clamp(self.min, self.max));
        if self.reversed {
            1.0 - position
        } else {
            position
        }
    }
}

impl RemotePageDecl {
    /// The stable key: `key`, else the name.
    pub fn stable_key(&self) -> &str {
        self.key.as_deref().unwrap_or(&self.name)
    }
}

impl NovaManifest {
    /// The page rules that need only the declarations; ranges are checked when pages are
    /// resolved ([`Self::resolved_pages`]).
    pub(super) fn validate_remote_pages(&self) -> Result<()> {
        let mut keys = HashSet::new();
        for page in &self.remote_pages {
            let label = format!("remote_page {:?}", page.name);
            check_name(format_args!("{label} name"), &page.name)?;
            if !keys.insert(page.stable_key()) {
                return Err(invalid(
                    &label,
                    format_args!(
                        "another page has the key {:?}; set `key` to tell them apart",
                        page.stable_key()
                    ),
                ));
            }
            if page.params.len() > PAGE_SIZE {
                return Err(invalid(
                    &label,
                    format_args!("at most {PAGE_SIZE} controls per page"),
                ));
            }
            if page.params.iter().all(|control| control.param().is_empty()) {
                return Err(invalid(&label, "no controls"));
            }
            let mut on_page = HashSet::new();
            for key in page.params.iter().map(RemoteControlDecl::param) {
                if key.is_empty() {
                    continue;
                }
                let Some(param) = self.params.iter().find(|param| param.key == key) else {
                    return Err(invalid(&label, format_args!("unknown parameter {key:?}")));
                };
                if !on_page.insert(key) {
                    return Err(invalid(
                        &label,
                        format_args!("{key:?} is on the page twice"),
                    ));
                }
                let unusable = if param.readonly {
                    Some("read-only")
                } else if param.hidden {
                    Some("hidden from hosts")
                } else if !param.automatable {
                    Some("not automatable")
                } else {
                    None
                };
                if let Some(why) = unusable {
                    return Err(invalid(
                        &label,
                        format_args!("{key:?} is {why}, so a controller or macro can't move it"),
                    ));
                }
            }
            for control in &page.params {
                if let RemoteControlDecl::Control(table) = control
                    && let Some(text) = &table.label
                {
                    check_name(format_args!("{label} {:?} label", table.param), text)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn validate_presets_section(&self) -> Result<()> {
        if let Some(author) = &self.presets.author {
            check_name("[presets] author", author)?;
        }
        let mut seen = HashSet::new();
        for tag in &self.presets.tags {
            if !is_tag_text(tag) {
                return Err(invalid(
                    "[presets] tags",
                    format_args!(
                        "{tag:?} must be non-empty text without '|' (the MediaBay separator)"
                    ),
                ));
            }
            if !seen.insert(tag.as_str()) {
                return Err(invalid(
                    "[presets] tags",
                    format_args!("{tag:?} is listed twice"),
                ));
            }
        }
        Ok(())
    }

    /// The pages with their controls resolved: host IDs, labels and macro ranges.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`](crate::Error::Invalid) when a control names a parameter that isn't in
    /// `params`, or its `range` isn't two different finite values inside the parameter's range.
    pub fn resolved_pages(&self, params: &[ResolvedParam]) -> Result<Vec<ResolvedPage>> {
        self.remote_pages
            .iter()
            .map(|page| {
                let label = format!("remote_page {:?}", page.name);
                let mut controls = Vec::with_capacity(PAGE_SIZE);
                for control in &page.params {
                    let key = control.param();
                    if key.is_empty() {
                        controls.push(None);
                        continue;
                    }
                    let param = params
                        .iter()
                        .find(|param| param.key == key)
                        .ok_or_else(|| invalid(&label, format_args!("unknown parameter {key:?}")))?;
                    let table = match control {
                        RemoteControlDecl::Control(table) => Some(table),
                        RemoteControlDecl::Key(_) => None,
                    };
                    let range = match table.and_then(|table| table.range) {
                        None => (param.min, param.max),
                        Some([from, to]) => {
                            let inside = |value: f64| {
                                value.is_finite() && value >= param.min && value <= param.max
                            };
                            if !(inside(from) && inside(to)) || from == to {
                                return Err(invalid(&label, format_args!("{key:?}: range must be two different values inside {}..={}", param.min, param.max)));
                            }
                            (from, to)
                        }
                    };
                    let name = if param.short_name.is_empty() {
                        &param.name
                    } else {
                        &param.short_name
                    };
                    controls.push(Some(ResolvedControl {
                        param: param.key.clone(),
                        id: param.id,
                        label: table
                            .and_then(|table| table.label.clone())
                            .unwrap_or_else(|| name.clone()),
                        range,
                    }));
                }
                controls.resize(PAGE_SIZE, None);
                Ok(ResolvedPage {
                    key: page.stable_key().to_string(),
                    id: param_id(page.stable_key()),
                    name: page.name.clone(),
                    section: page.section.clone(),
                    controls,
                })
            })
            .collect()
    }

    /// The factory presets' author: `[presets] author`, else the vendor.
    pub fn preset_author(&self) -> &str {
        self.presets
            .author
            .as_deref()
            .unwrap_or(&self.plugin.vendor)
    }

    /// Whether a preset may carry `tag`: a MediaBay character or a `[presets] tags` entry.
    pub fn is_known_preset_tag(&self, tag: &str) -> bool {
        crate::mediabay::CHARACTERS.contains(&tag) || self.presets.tags.iter().any(|t| t == tag)
    }
}

/// Text a tag may be: MediaBay joins several with `|`.
fn is_tag_text(tag: &str) -> bool {
    !tag.trim().is_empty() && !tag.contains('|') && !tag.chars().any(char::is_control)
}
