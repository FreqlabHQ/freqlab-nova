//! `nova new`: a project from the templates in the Nova checkout.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::errors::{CliError, CliResult, ErrorCode};

mod names;

use names::{au_subtype, crate_name_problem, four_char_code, random_uuid, slug, slug_of, title};

/// What `nova new` makes (`--kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// An audio effect: audio in, audio out.
    Effect,
    /// An instrument: notes in, audio out.
    Instrument,
    /// A plugin that hosts plugins (nova_host_kit's rack; its editor is the kit's web
    /// page, so `--ui` must stay `dom`).
    Rack,
}

impl Kind {
    /// The name as `--kind` takes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Effect => "effect",
            Self::Instrument => "instrument",
            Self::Rack => "rack",
        }
    }
}

/// The rack `nova new --kind rack` makes (`--rack-variant`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RackVariant {
    /// An effect rack: stereo or mono in and out, a sidechain, notes in and out.
    #[default]
    Effect,
    /// An effect rack at any speaker or ambisonic layout, input and output chosen apart.
    Surround,
    /// A MIDI effect rack: notes in and out, no audio.
    NoteEffect,
}

impl RackVariant {
    /// The name as `--rack-variant` takes it, and its template layer's folder.
    pub fn name(self) -> &'static str {
        match self {
            Self::Effect => "effect",
            Self::Surround => "surround",
            Self::NoteEffect => "note-effect",
        }
    }

    /// The rack's lib.rs placeholders: its `RackKind`, `RackAudio` and `LatencyMode`.
    fn values(self) -> [(&'static str, String); 3] {
        let declared = "RackAudio::new(nova_generated::IO_CONFIGS, nova_generated::BUSES)";
        let (kind, audio, latency) = match self {
            Self::Effect => ("Effect", declared.to_string(), "Exact"),
            Self::Surround => (
                "Effect",
                // Any input layout with any output layout.
                format!("{declared}.with_any_pair()"),
                "Exact",
            ),
            // A restart mid-phrase would cut the notes playing: new latency waits for a stop.
            Self::NoteEffect => (
                "NoteEffect",
                "RackAudio::NONE".to_string(),
                "ExactWhenStopped",
            ),
        };
        [
            ("RACK_KIND", kind.to_string()),
            ("RACK_AUDIO", audio),
            ("RACK_LATENCY", latency.to_string()),
        ]
    }
}

/// The editor `nova new` sets up (`--ui`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum UiOption {
    /// A web editor in React DOM (HTML, CSS, SVG).
    Dom,
    /// A web editor: an R3F scene with DOM controls.
    R3fHybrid,
    /// A web editor: the controls in the R3F scene.
    R3fFull,
    /// The plugin's own native editor (AppKit, Win32, X11): a fader per parameter to start from.
    Native,
    /// No editor: hosts show their generic controls.
    None,
}

impl UiOption {
    /// The name as `--ui` takes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Dom => "dom",
            Self::R3fHybrid => "r3f-hybrid",
            Self::R3fFull => "r3f-full",
            Self::Native => "native",
            Self::None => "none",
        }
    }

    /// Whether the editor is a web page in `src-gui/` (and the project a pnpm workspace).
    pub fn is_web(self) -> bool {
        matches!(self, Self::Dom | Self::R3fHybrid | Self::R3fFull)
    }
}

/// What `nova new` was asked for.
#[derive(Debug)]
pub struct NewOptions {
    /// The project directory: missing or empty. Its name gives the crate name.
    pub path: PathBuf,
    /// The plugin's display name; `None` for the directory name in title case.
    pub name: Option<String>,
    /// Effect, instrument or rack.
    pub kind: Kind,
    /// The editor.
    pub ui: UiOption,
    /// The vendor name.
    pub vendor: String,
    /// The reverse-DNS plugin ID; `None` for `com.<vendor>.<directory>`.
    pub id: Option<String>,
    /// For a rack, which one; `None` for the effect rack. Only with [`Kind::Rack`].
    pub rack_variant: Option<RackVariant>,
}

/// The project `nova new` made.
#[derive(Debug, Serialize)]
pub struct NewProject {
    /// Whether `create` made the directory (it was missing), for [`discard`].
    #[serde(skip)]
    pub created_dir: bool,
    /// The project directory, absolute.
    pub path: PathBuf,
    /// The plugin's display name.
    pub name: String,
    /// The plugin crate's name.
    pub package: String,
    /// The plugin ID.
    pub id: String,
    /// Effect, instrument or rack.
    pub kind: Kind,
    /// The editor.
    pub ui: UiOption,
    /// Every file written, sorted.
    pub files: Vec<PathBuf>,
}

/// Copies the template layers into `options.path`, filling placeholders. Generated files
/// (params.lock, nova.generated.ts) come from codegen afterwards. On failure nothing is
/// left behind, so the same command can be run again.
///
/// # Errors
///
/// - [`ErrorCode::TargetExists`] when the directory isn't empty.
/// - [`ErrorCode::Usage`] for a rack with an editor other than `dom`, a rack variant for
///   a kind other than a rack, a directory name that doesn't start with a letter or doesn't
///   make a valid crate name, or an empty or unusable `--name`, `--vendor` or `--id`.
/// - [`ErrorCode::NovaHomeNotFound`] when a template layer is missing from `nova_home`.
/// - [`ErrorCode::ManifestInvalid`] when the written plugin.toml doesn't parse.
/// - [`ErrorCode::Io`] when a file can't be read or written, or the system's random
///   generator fails (it makes the VST3 class ID).
pub fn create(nova_home: &Path, options: &NewOptions) -> CliResult<NewProject> {
    if options.kind == Kind::Rack && options.ui != UiOption::Dom {
        return Err(CliError::new(
            ErrorCode::Usage,
            format!(
                "a rack's editor is the host kit's web page: leave out `--ui {}`",
                options.ui.name()
            ),
        ));
    }
    if let Some(variant) = options.rack_variant
        && options.kind != Kind::Rack
    {
        return Err(CliError::new(
            ErrorCode::Usage,
            format!("`--rack-variant {}` is for `--kind rack`", variant.name()),
        ));
    }
    let rack_variant = options.rack_variant.unwrap_or_default();
    let path = std::path::absolute(&options.path)?;
    if path.exists()
        && std::fs::read_dir(&path)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(true)
    {
        return Err(CliError::new(
            ErrorCode::TargetExists,
            format!("{} exists and is not empty", path.display()),
        ));
    }
    let slug = slug(
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("plugin"),
    );
    if slug.is_empty() || !slug.starts_with(|c: char| c.is_ascii_lowercase()) {
        return Err(CliError::new(
            ErrorCode::Usage,
            "the project directory name must start with a letter",
        ));
    }
    let name = options.name.clone().unwrap_or_else(|| title(&slug));
    let crate_name = slug.replace('-', "_");
    if let Some(problem) = crate_name_problem(&crate_name) {
        return Err(CliError::new(
            ErrorCode::Usage,
            format!(
                "the project directory names the plugin's crate, and `{crate_name}` {problem}: pick another directory name"
            ),
        ));
    }
    let vendor_slug = slug_of(&options.vendor);
    let id = options.id.clone().unwrap_or_else(|| {
        format!(
            "com.{}.{slug}",
            if vendor_slug.is_empty() {
                "example"
            } else {
                &vendor_slug
            }
        )
    });
    check_inputs(&name, &options.vendor, &id)?;
    let mut values = BTreeMap::from([
        ("NAME", name.clone()),
        ("CRATE", crate_name.clone()),
        ("SLUG", slug),
        ("ID", id.clone()),
        ("VENDOR", options.vendor.clone()),
        ("AU_MANUFACTURER", four_char_code(&options.vendor, "Nova")),
        ("AU_SUBTYPE", au_subtype(&name, &id)),
        ("VST3_COMPONENT", random_uuid()?),
        (
            "NOVA_PATH",
            nova_home.display().to_string().replace('\\', "/"),
        ),
        ("YEAR", current_year().to_string()),
        ("RUST_TOOLCHAIN", rust_toolchain(&nova_home)?),
    ]);
    values.extend(rack_variant.values());
    let nova_path = values["NOVA_PATH"].clone();
    values.extend(
        editor_values(options.ui)
            .map(|(key, value)| (key, value.replace("{{NOVA_PATH}}", &nova_path))),
    );

    let templates = nova_home.join("templates");
    let layers = match options.kind {
        // The project's own layer, then a Cargo workspace naming the kit's crates.
        Kind::Rack => vec![
            (templates.join("project"), path.clone()),
            (templates.join("project-web"), path.clone()),
            (templates.join("rack/project"), path.clone()),
            (templates.join("rack/plugin"), path.join("src-plugin")),
            (
                templates.join("rack/variant").join(rack_variant.name()),
                path.join("src-plugin"),
            ),
            (templates.join("rack/ui"), path.join("src-gui")),
        ],
        Kind::Effect | Kind::Instrument => {
            let kind = options.kind.name();
            let mut layers: Vec<(PathBuf, PathBuf)> = vec![
                (templates.join("project"), path.clone()),
                (templates.join("plugin/common"), path.join("src-plugin")),
                (templates.join("plugin").join(kind), path.join("src-plugin")),
            ];
            match options.ui {
                UiOption::Dom | UiOption::R3fHybrid | UiOption::R3fFull => {
                    layers.push((templates.join("project-web"), path.clone()));
                    layers.push((templates.join("ui/common"), path.join("src-gui")));
                    // Kind-specific editor parts (the keyboard is for instruments).
                    layers.push((templates.join("ui/kind").join(kind), path.join("src-gui")));
                    if options.ui != UiOption::Dom {
                        layers.push((templates.join("ui/r3f-common"), path.join("src-gui")));
                    }
                    layers.push((
                        templates.join("ui").join(options.ui.name()),
                        path.join("src-gui"),
                    ));
                }
                UiOption::Native => {
                    layers.push((templates.join("native"), path.join("src-plugin")));
                }
                UiOption::None => {}
            }
            layers
        }
    };
    for (source, _) in &layers {
        if !source.is_dir() {
            return Err(CliError::new(
                ErrorCode::NovaHomeNotFound,
                format!("template layer {} is missing", source.display()),
            ));
        }
    }
    let created_dir = !path.exists();
    let mut files = Vec::new();
    let written = layers
        .iter()
        .try_for_each(|(source, target)| copy_layer(source, source, target, &values, &mut files))
        .and_then(|()| {
            // The project's own plugin.toml must read back (an ID or name that slipped
            // past the checks above fails here, not in the first build).
            let manifest = path.join("src-plugin").join("plugin.toml");
            let text = std::fs::read_to_string(&manifest)?;
            nova_manifest::NovaManifest::parse(&text)
                .map(|_| ())
                .map_err(|error| CliError::new(ErrorCode::ManifestInvalid, error.to_string()))
        });
    if let Err(error) = written {
        discard(&path, created_dir);
        return Err(error);
    }
    // A file a later layer wrote over an earlier one's is one file.
    files.sort();
    files.dedup();
    Ok(NewProject {
        created_dir,
        path,
        name,
        package: crate_name,
        id,
        kind: options.kind,
        ui: options.ui,
        files,
    })
}

/// The placeholders that differ with the editor: `nova`'s feature, plugin.toml's
/// `[ui]`, the native editor's hooks in the DSP, and the project notes. Each is empty or
/// starts with a line break, so a template ends the line before it with the placeholder
/// and an empty value leaves no blank line.
fn editor_values(ui: UiOption) -> [(&'static str, String); 10] {
    let web = ui.is_web();
    let feature = match ui {
        UiOption::Native => "native-editor",
        UiOption::None => "plugin",
        _ => "editor",
    };
    let ui_section = match ui {
        UiOption::None => "\noption = \"none\"".to_string(),
        UiOption::Native => "\noption = \"native\"\nsize = [640, 420]\nmin_size = [320, 200]\nmax_size = [1600, 1000]".to_string(),
        _ => format!(
            "\n# Painted before the editor draws (no white flash): nova-theme's page background.\nbackground = \"#d2d1cb\"\noption = \"{}\"\nsize = [640, 420]\nmin_size = [480, 340]\nmax_size = [1600, 1000]",
            ui.name()
        ),
    };
    let native = ui == UiOption::Native;
    let pick = |native_text: &str, web_text: &str, none_text: &str| {
        match ui {
            UiOption::Native => native_text,
            UiOption::None => none_text,
            _ => web_text,
        }
        .to_string()
    };
    [
        ("NOVA_FEATURE", feature.to_string()),
        ("UI_SECTION", ui_section),
        (
            "NATIVE_EDITOR_DEPENDENCIES",
            if native { NATIVE_DEPENDENCIES } else { "" }.to_string(),
        ),
        (
            "DSP_EDITOR",
            if native { DSP_EDITOR } else { "" }.to_string(),
        ),
        (
            "EDITOR_MODULE",
            if native { EDITOR_MODULE } else { "" }.to_string(),
        ),
        (
            "EDITOR_SUMMARY",
            pick(
                "its own native editor in `src-plugin/src/editor/` (AppKit, Win32, X11)",
                &format!("a React editor in `src-gui/` ({})", ui.name()),
                "no editor (hosts show their generic controls)",
            ),
        ),
        (
            "EDITOR_LAYOUT_ROWS",
            pick(
                "\n| `src-plugin/src/editor/` | The native editor: `Panel` (what to draw, what the pointer does) and its AppKit, Win32 and X11 views |",
                "\n| `src-gui/src/` | The editor (React; hooks from `@freqlab/nova-react`) |\n| `src-gui/src/nova.generated.ts` | Generated from plugin.toml (parameter and signal keys, typed). Don't edit; run `nova codegen` |",
                "",
            ),
        ),
        (
            "EDITOR_COMMAND_ROWS",
            if web { WEB_COMMAND_ROWS } else { "" }.to_string(),
        ),
        (
            "EDITOR_RULES",
            pick(NATIVE_EDITOR_RULES, WEB_EDITOR_RULES, ""),
        ),
        (
            "README_EDITOR",
            pick(
                "\n- `src-plugin/src/editor/`: the native editor (AppKit on macOS, Win32 on Windows, X11 on Linux).",
                "\n- `src-gui/src/App.tsx`: the editor.",
                "",
            ),
        ),
    ]
}

/// The native editor's platform crates, after `nova` in `[dependencies]`.
const NATIVE_DEPENDENCIES: &str = r#"

# The native editor's views: AppKit, looked up at run time (linked for the text
# attributes' keys)...
[target.'cfg(target_os = "macos")'.dependencies]
objc2 = "0.6"
objc2-app-kit = { version = "0.3", default-features = false, features = ["std", "objc2-core-foundation", "NSAttributedString", "NSBezierPath", "NSColor", "NSEvent", "NSFont", "NSResponder", "NSStringDrawing", "NSView"] }
objc2-foundation = { version = "0.3", default-features = false, features = ["std", "NSDictionary", "NSGeometry", "NSString"] }

# ...a Win32 child window painted with GDI...
[target.'cfg(windows)'.dependencies]
windows-sys = { version = "0.59", features = ["Win32_Foundation", "Win32_Graphics_Gdi", "Win32_System_LibraryLoader", "Win32_UI_Input_KeyboardAndMouse", "Win32_UI_WindowsAndMessaging"] }

# ...and an X11 child window drawn with Xlib, opened at run time (no X library is linked,
# so the plugin loads on a machine without a display).
[target.'cfg(target_os = "linux")'.dependencies]
x11-dl = "2.21""#;

/// `Dsp::editor`, after the DSP's last method.
const DSP_EDITOR: &str = "

    // The native editor (`src/editor.rs`). Not in the web build (`nova web`).
    #[cfg(not(target_family = \"wasm\"))]
    fn editor() -> Option<Box<dyn nova::prelude::Editor>> {
        editor::create()
    }";

/// The editor module, after `export_plugin!`.
const EDITOR_MODULE: &str = "

#[cfg(not(target_family = \"wasm\"))]
mod editor;";

const WEB_COMMAND_ROWS: &str = "
| `nova dev` | The editor in a browser with mock parameters (no DAW needed) |
| `nova web --serve` | The plugin running in a browser: real DSP as WebAssembly behind the editor. For demos and quick listening |";

const WEB_EDITOR_RULES: &str = "

## Rules for the editor

- Parameters: `useParam(\"key\")` returns the value and setters with host gestures; use
  `Knob`, `useParamDrag` or `ParamPanel` rather than setting values on every pointer
  move by hand. Keys are typed: a wrong key is a type error after `nova codegen`.
- Audio-rate data (meters, scopes, spectra) comes from `[[signal]]` declarations through
  `useSignal`, `useSignalFrame` or `useSignalEnvelope`. Animate it in `useAnimationFrame`
  (return `true` while it still moves) or R3F's `useFrame` (call `invalidate()` while it
  moves) through refs, not React state: the frame loop sleeps when nothing moves.
- The editor makes no network calls unless `[ui] allowed_origins` lists the origin.
- Test UI changes with `nova dev` (browser, mock host) before building.";

const NATIVE_EDITOR_RULES: &str = "

## Rules for the editor

- It is a child view of the host's window, on the host's GUI thread: never a window or
  an event loop of its own, and closing it (dropping the `EditorWindow`) releases
  everything at once.
- Edit a parameter inside a gesture: `begin_edit`, `set_param` as the pointer moves,
  `end_edit`, so the host records one automation pass. Catch up with automation and
  presets in `idle` (`drain_param_changes`).
- For meters and other audio-rate data, send from the DSP with `Block::send_to_editor`
  and drain in `idle` (`drain_messages`).
- Objective-C class names are process-wide: keep them unique to the plugin (the views
  name theirs after the crate).";

/// Undoes `create` and whatever ran in the project since (codegen, an install): removes
/// the directory if `create` made it, else everything in it, since it was empty before.
pub fn discard(path: &Path, created_dir: bool) {
    if created_dir {
        let _ = std::fs::remove_dir_all(path);
    } else if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let entry = entry.path();
            let _ = if entry.is_dir() && !entry.is_symlink() {
                std::fs::remove_dir_all(&entry)
            } else {
                std::fs::remove_file(&entry)
            };
        }
    }
}

/// `--name`, `--vendor` and `--id` before anything is written.
fn check_inputs(name: &str, vendor: &str, id: &str) -> CliResult<()> {
    for (flag, value) in [("--name", name), ("--vendor", vendor)] {
        if value.trim().is_empty() || value.chars().any(char::is_control) {
            return Err(CliError::new(
                ErrorCode::Usage,
                format!("{flag} must be non-empty text without control characters"),
            ));
        }
    }
    // The name is also the bundles' file name (`<name>.clap`, `<name>.vst3`).
    if let Some(problem) = nova_build_ops::file_name_problem(name) {
        return Err(CliError::new(
            ErrorCode::Usage,
            format!("--name {name:?} names the plugin's files, so it {problem}"),
        ));
    }
    let reverse_dns = id.contains('.')
        && id.split('.').all(|part| !part.is_empty())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    if !reverse_dns {
        return Err(CliError::new(
            ErrorCode::Usage,
            format!(
                "--id {id:?} must be reverse-DNS: ASCII letters, digits and '-' in dot-separated parts (com.you.delay)"
            ),
        ));
    }
    Ok(())
}

/// Escapes a placeholder value for where it lands: inside a double-quoted string in
/// TOML, JSON, TypeScript or Rust (backslash and quote escapes), or HTML text. Outside
/// quotes (comments, Markdown, identifiers) the value goes in as it is.
fn escape_for(extension: &str, line_before: &str, value: &str) -> String {
    let in_string = || {
        let mut quotes = 0;
        let mut escaped = false;
        for c in line_before.chars() {
            match c {
                '\\' if !escaped => escaped = true,
                '"' if !escaped => quotes += 1,
                _ => escaped = false,
            }
        }
        quotes % 2 == 1
    };
    match extension {
        "html" => value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;"),
        "toml" | "json" | "ts" | "tsx" | "js" | "rs" if in_string() => {
            let mut out = String::with_capacity(value.len());
            for c in value.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '"' => out.push_str("\\\""),
                    _ => out.push(c),
                }
            }
            out
        }
        _ => value.to_string(),
    }
}

/// The Rust release Nova pins (the channel in its `rust-toolchain.toml`), which a new
/// project pins too: Nova's crates need it, and a hot-reloaded DSP has to come from the
/// compiler that built the plugin.
fn rust_toolchain(nova_home: &Path) -> CliResult<String> {
    let path = nova_home.join("rust-toolchain.toml");
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                let value = line
                    .strip_prefix("channel")?
                    .trim_start()
                    .strip_prefix('=')?;
                Some(value.trim().trim_matches('"').to_string())
            })
        })
        .filter(|channel| !channel.is_empty())
        .ok_or_else(|| {
            CliError::new(
                ErrorCode::NovaHomeNotFound,
                format!("{} names no Rust channel", path.display()),
            )
        })
}

fn copy_layer(
    root: &Path,
    directory: &Path,
    target: &Path,
    values: &BTreeMap<&str, String>,
    files: &mut Vec<PathBuf>,
) -> CliResult<()> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let source = entry.path();
        if source.is_dir() {
            copy_layer(root, &source, target, values, files)?;
            continue;
        }
        let relative = source.strip_prefix(root).map_err(|error| {
            CliError::new(ErrorCode::Internal, format!("template path: {error}"))
        })?;
        let mut destination = target.join(relative);
        let file_name = destination
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        let templated = file_name.ends_with(".tmpl");
        let mut file_name = file_name.trim_end_matches(".tmpl").to_string();
        // Dotfiles are stored without the dot so packaging tools keep them.
        if file_name == "gitignore" {
            file_name = ".gitignore".into();
        }
        destination.set_file_name(&file_name);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if templated {
            let text = std::fs::read_to_string(&source)?;
            let extension = Path::new(&file_name)
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_default()
                .to_string();
            let filled = fill_with(&text, values, |before, value| {
                escape_for(&extension, before, value)
            })?;
            std::fs::write(&destination, filled)?;
        } else {
            std::fs::copy(&source, &destination)?;
        }
        files.push(destination);
    }
    Ok(())
}

/// Replaces `{{KEY}}`; an unknown key is a template bug.
#[cfg(test)]
fn fill(text: &str, values: &BTreeMap<&str, String>) -> CliResult<String> {
    fill_with(text, values, |_, value| value.to_string())
}

/// [`fill`], passing each value through `escape(line so far, value)`.
fn fill_with(
    text: &str,
    values: &BTreeMap<&str, String>,
    escape: impl Fn(&str, &str) -> String,
) -> CliResult<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let key = &after[..end];
        let value = values.get(key).ok_or_else(|| {
            CliError::new(
                ErrorCode::Internal,
                format!("template placeholder {{{{{key}}}}} has no value"),
            )
        })?;
        let line_start = out.rfind('\n').map_or(0, |at| at + 1);
        let escaped = escape(&out[line_start..], value);
        out.push_str(&escaped);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn current_year() -> u64 {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() / 86_400);
    // Good to a day either side of New Year, which is all a copyright line needs.
    1970 + (days * 400) / 146_097
}

#[cfg(test)]
mod tests;
