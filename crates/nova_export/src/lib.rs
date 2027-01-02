//! DAW exporters: files other hosts read, projected from plugin.toml's `[[remote_page]]`s
//! and the factory presets in `presets/*.json`.
//!
//! | Kind | Writes | For |
//! | --- | --- | --- |
//! | `vst3` | `.vstpreset` with a MediaBay `Info` chunk | Cubase, Nuendo, Studio Pro, any VST3 host |
//! | `au` | `.aupreset` (the unit's `ClassInfo`) | Logic, MainStage, any AU host |
//! | `reaper` | `.RfxChain`, a VST3 and a CLAP one per preset | REAPER |
//! | `ableton` | `.adg` Racks with macros and `.adv` presets, from Live-saved templates | Ableton Live |
//! | `nks` | a JSON description and state files per preset | converting to NKS with NI's SDK |
//! | `lv2` | a preset bundle (`pset:Preset`s with port values and state) | any LV2 host |
//!
//! Every exporter reads one [`PluginExport`]: the plugin's identity, its parameters, its
//! pages and each preset with the state the plugin itself would save for it.

#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

use std::path::{Path, PathBuf};

use nova_manifest::file_name::{FileNameProblem, check_file_name};

pub mod ableton;
pub mod aupreset;
mod model;
pub mod nks;
pub mod pset;
pub mod rfxchain;
mod state;
pub mod vstpreset;

pub use model::{AuCodes, ExportPreset, PluginExport};

/// What failed, with the path or field to fix. Exhaustive on purpose: `nova export` gives
/// each variant its own stable error code, so a new one must be given a code too.
#[derive(Debug)]
pub enum ExportError {
    /// plugin.toml, a preset file or a page is invalid.
    Manifest(String),
    /// Reading or writing a file failed.
    Io {
        /// The file or folder that failed.
        path: PathBuf,
        /// The OS error.
        error: std::io::Error,
    },
    /// `nova export ableton` without a Live-saved template; the message says how to save one.
    MissingTemplate(String),
    /// A template that isn't a Live-saved file, or lacks what the exporter substitutes.
    Template {
        /// The template file.
        path: PathBuf,
        /// What is wrong with it, and how to fix it.
        message: String,
    },
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Manifest(message) | Self::MissingTemplate(message) => f.write_str(message),
            Self::Io { path, error } => write!(f, "{}: {error}", path.display()),
            Self::Template { path, message } => write!(f, "{}: {message}", path.display()),
        }
    }
}

impl std::error::Error for ExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// The result of an export step.
pub type Result<T> = std::result::Result<T, ExportError>;

/// One exporter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExportKind {
    /// `.vstpreset` files with MediaBay metadata.
    Vst3,
    /// `.aupreset` files.
    Au,
    /// REAPER `.RfxChain` files, one VST3 and one CLAP per preset.
    Reaper,
    /// Ableton Live `.adg` Racks and `.adv` device presets, from Live-saved templates.
    Ableton,
    /// An NKS-ready bundle: `nks.json` and a state file per preset.
    Nks,
    /// An LV2 preset bundle: `pset:Preset`s for the plugin and its layout variants.
    Lv2,
}

impl ExportKind {
    /// Every exporter, in the order `nova export` lists them.
    pub const ALL: [Self; 6] = [
        Self::Vst3,
        Self::Au,
        Self::Reaper,
        Self::Ableton,
        Self::Nks,
        Self::Lv2,
    ];

    /// The name `nova export` takes, and the folder its files go to.
    pub fn name(self) -> &'static str {
        match self {
            Self::Vst3 => "vst3",
            Self::Au => "au",
            Self::Reaper => "reaper",
            Self::Ableton => "ableton",
            Self::Nks => "nks",
            Self::Lv2 => "lv2",
        }
    }

    /// The exporter [`name`](Self::name) returns `name` for; `None` for an unknown name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// Writes `kind`'s files for `plugin` under `out/<kind>/`, returning their paths.
/// Files already there are replaced whole; files the export doesn't write are left.
///
/// # Errors
///
/// - [`ExportError::Io`] when a folder or file can't be written.
/// - [`ExportError::Manifest`] when a preset's state or a file's contents can't be
///   serialized.
/// - For [`ExportKind::Ableton`], [`ExportError::MissingTemplate`] when the plugin has no
///   template, [`ExportError::Io`] when one can't be read, and [`ExportError::Template`]
///   when one isn't Live-saved or lacks an element a preset needs.
pub fn export(plugin: &PluginExport, kind: ExportKind, out: &Path) -> Result<Vec<PathBuf>> {
    let out = out.join(kind.name());
    match kind {
        ExportKind::Vst3 => vstpreset::export(plugin, &out),
        ExportKind::Au => aupreset::export(plugin, &out),
        ExportKind::Reaper => rfxchain::export(plugin, &out),
        ExportKind::Ableton => ableton::export(plugin, &out, ableton::Templates::LiveSaved),
        ExportKind::Nks => nks::export(plugin, &out),
        ExportKind::Lv2 => pset::export(plugin, &out),
    }
}

/// Writes `bytes` to `path` whole, creating its folder: a failed write leaves a file
/// already there as it was.
fn write_file(path: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let io = |error| ExportError::Io {
        path: path.to_path_buf(),
        error,
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io)?;
    }
    nova_files::write_atomically(path, bytes).map_err(io)?;
    Ok(path.to_path_buf())
}

/// A name as a single file name on every OS, so a path joined from it stays in its
/// folder. Each problem [`check_file_name`] reports is repaired in turn.
fn file_name(name: &str) -> String {
    let mut name = name.to_string();
    // Each repair removes the problem it answers and brings none back, so this ends.
    loop {
        name = match check_file_name(&name) {
            Ok(()) => return name,
            Err(
                FileNameProblem::Separator(c)
                | FileNameProblem::Control(c)
                | FileNameProblem::Forbidden(c),
            ) => name.replace(c, "-"),
            Err(FileNameProblem::Edge(_)) => name.trim_matches(['.', ' ']).to_string(),
            Err(FileNameProblem::Empty | FileNameProblem::DotName) => "Untitled".to_string(),
            Err(FileNameProblem::Reserved) => format!("_{name}"),
        };
    }
}

/// XML text and attribute escaping.
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_safe_everywhere() {
        assert_eq!(file_name("Warm Pad"), "Warm Pad");
        assert_eq!(file_name("A/B: C?"), "A-B- C-");
        assert_eq!(file_name("Dots... "), "Dots");
        assert_eq!(file_name("  "), "Untitled");
        assert_eq!(file_name(" .hidden"), "hidden");
    }

    #[test]
    fn a_file_is_replaced_whole_or_not_at_all() {
        let dir = std::env::temp_dir().join(format!("nova-export-whole-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let names = |folder: &Path| {
            let mut names: Vec<_> = std::fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };

        let preset = dir.join("presets/Warm Pad.vstpreset");
        assert_eq!(write_file(&preset, b"first").unwrap(), preset);
        write_file(&preset, b"second").unwrap();
        assert_eq!(std::fs::read(&preset).unwrap(), b"second");
        assert_eq!(names(&dir.join("presets")), ["Warm Pad.vstpreset"]);

        // A folder with something in it can't be replaced by a file: the write fails,
        // the folder stays, and no temporary file is left beside it.
        let taken = dir.join("taken");
        std::fs::create_dir(&taken).unwrap();
        std::fs::write(taken.join("kept"), b"x").unwrap();
        assert!(matches!(
            write_file(&taken, b"new"),
            Err(ExportError::Io { path, .. }) if path == taken
        ));
        assert_eq!(names(&dir), ["presets", "taken"]);
        assert_eq!(std::fs::read(taken.join("kept")).unwrap(), b"x");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_file_name_passes_the_manifest_check() {
        for name in [
            "", ".", "a/b", "x\ty", "CON", "nul.txt", " . ", "a<b>c", "ok",
        ] {
            assert_eq!(check_file_name(&file_name(name)), Ok(()), "{name:?}");
        }
    }

    #[test]
    fn a_file_name_never_leaves_its_folder_or_names_a_device() {
        for hostile in [
            "..",
            ".",
            "../../x",
            "/etc/passwd",
            "a\\..\\b",
            "C:\\x",
            "a\0b",
        ] {
            let name = file_name(hostile);
            let joined = Path::new("out").join(format!("{name}.ext"));
            let parts: Vec<_> = joined.components().collect();
            assert_eq!(parts.len(), 2, "{hostile:?} became {name:?}");
            assert!(
                matches!(parts[1], std::path::Component::Normal(_)),
                "{hostile:?} became {name:?}"
            );
            assert!(!name.contains(['/', '\\', ':', '\0']), "{hostile:?}");
        }
        assert_eq!(file_name(".."), "Untitled");
        for device in ["CON", "nul", "COM1", "lpt9", "Aux.wide", "NUL .x"] {
            assert_eq!(file_name(device), format!("_{device}"), "{device}");
        }
        for plain in ["Console", "COM10", "COM0", "Nully", "LPT", "Cöm1"] {
            assert_eq!(file_name(plain), plain);
        }
    }

    #[test]
    fn kinds_round_trip_their_names() {
        for kind in ExportKind::ALL {
            assert_eq!(ExportKind::from_name(kind.name()), Some(kind));
        }
        assert_eq!(ExportKind::from_name("bitwig"), None);
    }
}
