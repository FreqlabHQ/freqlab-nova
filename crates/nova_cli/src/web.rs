//! `nova web`: a static web page that runs the plugin in a browser. The DSP is compiled to
//! WebAssembly and runs in an AudioWorklet; the editor is the same React app the plugin
//! shows. Host the folder anywhere (it needs no server code), or embed it in an iframe.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;
use serde_json::json;

use crate::errors::{CliError, CliResult, ErrorCode};
use crate::process::run_tool;

const WASM_TARGET: &str = "wasm32-unknown-unknown";

/// What `nova web` builds.
#[derive(Debug)]
pub struct WebRequest<'a> {
    /// The cargo workspace root.
    pub root: &'a Path,
    /// The cargo package of the plugin.
    pub package: &'a str,
    /// The plugin's ID (plugin.toml), which a WebAudioModule is identified by.
    pub plugin_id: &'a str,
    /// The plugin's src-gui folder.
    pub gui: &'a Path,
    /// The output folder, emptied first (see [`build`]).
    pub out: &'a Path,
    /// A looping audio file effects play by default.
    pub input: Option<&'a Path>,
    /// Whether the page shows its input/MIDI toolbar.
    pub toolbar: bool,
    /// Also package a WebAudioModule (WAM 2.0): `wam.js` and `descriptor.json`.
    pub wam: bool,
    /// Send tool output to stderr (JSON mode).
    pub quiet_stdout: bool,
}

/// What `nova web` built.
#[derive(Debug, Clone, Serialize)]
pub struct WebBuild {
    /// The WebAudioModule, with `--wam`.
    pub wam: Option<WamPackage>,
    /// The output folder, absolute.
    pub out: PathBuf,
    /// The plugin's WebAssembly module in `out`.
    pub wasm: PathBuf,
    /// The module's size in bytes.
    pub wasm_bytes: u64,
    /// Whether wasm-opt shrank the module (it's optional).
    pub wasm_optimized: bool,
    /// The demo audio file's name in `out`, with `--input`.
    pub input: Option<String>,
    /// One line for the terminal.
    pub summary: String,
    /// Where the preview server answers, with `--serve`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Whether the preview server is running, with `--serve`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
}

/// The WebAudioModule `nova web --wam` packaged.
#[derive(Debug, Clone, Serialize)]
pub struct WamPackage {
    /// `wam.js`, the module's entry.
    pub entry: PathBuf,
    /// `descriptor.json`.
    pub descriptor: PathBuf,
    /// The plugin crate's version, which the module and descriptor carry.
    pub version: String,
}

/// Builds the page into `request.out`, which is emptied first: refused when that would
/// delete anything but an earlier web build.
///
/// # Errors
///
/// - [`ErrorCode::Usage`] when `out` holds something other than an earlier web build, or
///   the `--input` file doesn't exist.
/// - [`ErrorCode::ToolMissing`] when the `wasm32-unknown-unknown` target, cargo or pnpm
///   isn't installed.
/// - [`ErrorCode::BuildFailed`] when the WebAssembly or editor build fails, the editor's
///   index.html has no `<head>`, or (with `--wam`) the bindings are missing or the module
///   doesn't build.
/// - [`ErrorCode::ManifestInvalid`] when `--wam` can't read the plugin crate's version.
/// - [`ErrorCode::Io`] when a file can't be read, copied or written.
pub fn build(request: &WebRequest<'_>) -> CliResult<WebBuild> {
    let out = std::path::absolute(request.out)?;
    check_out_dir(&out)?;
    require_wasm_target()?;
    if let Some(input) = request.input
        && !input.is_file()
    {
        return Err(CliError::new(
            ErrorCode::Usage,
            format!("--input {}: no such file", input.display()),
        ));
    }

    // The DSP, in release (debug WebAssembly is many times slower), as a cdylib only:
    // with the crate's `rlib` (for its tests) in the build cargo would skip LTO.
    let mut cargo = Command::new("cargo");
    cargo
        .args([
            "rustc",
            "--release",
            "--lib",
            "--crate-type",
            "cdylib",
            "--target",
            WASM_TARGET,
            "-p",
        ])
        .arg(request.package)
        .current_dir(request.root);
    run_tool(
        &mut cargo,
        "cargo rustc (wasm32)",
        ErrorCode::BuildFailed,
        request.quiet_stdout,
    )?;
    let target_dir = nova_build_ops::cargo_target_dir(request.root);
    let wasm = target_dir
        .join(WASM_TARGET)
        .join("release")
        .join(format!("{}.wasm", request.package.replace('-', "_")));
    if !wasm.is_file() {
        return Err(CliError::new(
            ErrorCode::BuildFailed,
            format!(
                "{} wasn't built (cargo rustc --crate-type cdylib succeeded without it)",
                wasm.display()
            ),
        ));
    }

    // The editor, with relative URLs so the folder works under any path.
    let mut vite = nova_build_ops::tool_command("pnpm");
    vite.args([
        "exec",
        "vite",
        "build",
        "--base",
        "./",
        "--emptyOutDir",
        "--outDir",
    ])
    .arg(&out)
    .current_dir(request.gui);
    run_tool(
        &mut vite,
        "vite build",
        ErrorCode::BuildFailed,
        request.quiet_stdout,
    )?;
    // Recordings are for the browser mode without DSP; the web build streams real signals.
    let _ = std::fs::remove_dir_all(out.join("recordings"));
    // Mark the page as a web build, so the editor looks for nova-web.json (other pages
    // don't, and don't log a 404 for it).
    let index = out.join("index.html");
    let html = std::fs::read_to_string(&index)?;
    if let Some(marked) = mark_web_page(&html)? {
        std::fs::write(&index, marked)?;
    }

    // The DSP and the page config.
    let wasm_out = out.join("plugin.wasm");
    std::fs::copy(&wasm, &wasm_out)?;
    let optimized = optimize(&wasm_out);
    let input = match request.input {
        Some(input) => {
            let name = format!(
                "demo.{}",
                input
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .unwrap_or("wav")
            );
            std::fs::copy(input, out.join(&name))?;
            Some(name)
        }
        None => None,
    };
    let mut config = json!({
        "format": "nova-web",
        "version": 1,
        "wasm": "plugin.wasm",
        "toolbar": request.toolbar,
    });
    if let Some(input) = &input {
        config["input"] = json!(input);
    }
    std::fs::write(
        out.join("nova-web.json"),
        serde_json::to_vec_pretty(&config)
            .map_err(|error| CliError::new(ErrorCode::Internal, error.to_string()))?,
    )?;
    let wam = if request.wam {
        Some(package_wam(request, &out)?)
    } else {
        None
    };
    let wasm_bytes = std::fs::metadata(&wasm_out)?.len();
    Ok(WebBuild {
        summary: format!(
            "web build in {} ({} KB of WebAssembly{}); serve the folder over http(s) and open index.html",
            out.display(),
            wasm_bytes / 1024,
            if optimized { ", wasm-opt" } else { "" }
        ),
        wam,
        out,
        wasm: wasm_out,
        wasm_bytes,
        wasm_optimized: optimized,
        input,
        url: None,
        running: None,
    })
}

/// The WAM entry `nova web --wam` bundles: the module class, with the WebAssembly and the
/// editor page (as the WAM's GUI) next to it.
const WAM_ENTRY: &str = r#"import { defineNovaWam } from "@freqlab/nova-core/wam";
import * as bindings from "./src/nova.generated";

// Built, not literal, URLs: Vite would otherwise treat them as assets of this folder
// (and inline the editor's source index.html). They resolve next to wam.js.
const here = (file: string) => new URL("./" + file, import.meta.url);

export default defineNovaWam({
  bindings,
  wasm: here("plugin.wasm"),
  gui: here("index.html"),
  version: __NOVA_VERSION__,
});
"#;

/// Library build of the entry, for ES2022 (the WAM SDK's worklet code needs class fields
/// left alone).
const WAM_VITE_CONFIG: &str = r#"import { defineConfig } from "vite";
export default defineConfig({
  define: { __NOVA_VERSION__: JSON.stringify(process.env.NOVA_WAM_VERSION ?? "0.0.0") },
  // Not the editor's public/ folder (recordings): the page build already placed it.
  publicDir: false,
  build: {
    target: "es2022",
    outDir: process.env.NOVA_WAM_OUT,
    emptyOutDir: false,
    lib: { entry: "./.nova-wam-entry.ts", formats: ["es"], fileName: () => "wam.js" },
  },
});
"#;

/// Bundles `wam.js` into `out` (next to plugin.wasm and index.html) and writes
/// `descriptor.json`. The entry and config are written into the editor folder for the
/// build (so its dependencies resolve) and removed after.
fn package_wam(request: &WebRequest<'_>, out: &Path) -> CliResult<WamPackage> {
    let bindings = request.gui.join("src").join("nova.generated.ts");
    if !bindings.is_file() {
        return Err(CliError::new(
            ErrorCode::BuildFailed,
            format!("{} is missing (run nova codegen)", bindings.display()),
        ));
    }
    let version = wam_version(request.gui)?;
    let entry = request.gui.join(".nova-wam-entry.ts");
    let config = request.gui.join(".nova-wam.vite.config.mjs");
    std::fs::write(&entry, WAM_ENTRY)?;
    std::fs::write(&config, WAM_VITE_CONFIG)?;
    let mut vite = nova_build_ops::tool_command("pnpm");
    vite.args(["exec", "vite", "build", "--config"])
        .arg(&config)
        .env("NOVA_WAM_OUT", out)
        .env("NOVA_WAM_VERSION", &version)
        .current_dir(request.gui);
    let built = run_tool(
        &mut vite,
        "vite build (WAM)",
        ErrorCode::BuildFailed,
        request.quiet_stdout,
    );
    let _ = std::fs::remove_file(&entry);
    let _ = std::fs::remove_file(&config);
    built?;
    std::fs::write(
        out.join("descriptor.json"),
        serde_json::to_vec_pretty(&wam_descriptor(request.plugin_id, &version))
            .map_err(|error| CliError::new(ErrorCode::Internal, error.to_string()))?,
    )?;
    Ok(WamPackage {
        entry: out.join("wam.js"),
        descriptor: out.join("descriptor.json"),
        version,
    })
}

/// The plugin crate's version, which the module and its descriptor carry. The crate is
/// `src-plugin` beside the editor's folder.
fn wam_version(gui: &Path) -> CliResult<String> {
    let cargo = gui.with_file_name("src-plugin").join("Cargo.toml");
    let no_version = |cause: &dyn std::fmt::Display| {
        CliError::new(
            ErrorCode::ManifestInvalid,
            format!(
                "--wam needs the plugin's version, from `[package]` of {} (or the workspace's, with `version.workspace = true`): {cause}",
                cargo.display()
            ),
        )
    };
    nova_manifest::read_cargo_package_info(&cargo)
        .map_err(|error| no_version(&error))?
        .version
        .ok_or_else(|| no_version(&"it has no `version`"))
}

/// What WAM catalogs and hosts read before loading the module.
fn wam_descriptor(plugin_id: &str, version: &str) -> serde_json::Value {
    json!({
        "identifier": plugin_id,
        "version": version,
        "apiVersion": "2.0.0",
        "entry": "wam.js",
        "gui": "index.html",
    })
}

const WEB_META: &str = "<meta name=\"nova-web\" content=\"nova-web.json\" />";

/// `html` with the nova-web meta tag at the start of its head (`None` if it has one).
/// Finds `<head>` in any case and with attributes; a page without a head tag is an
/// error, since without the tag the editor wouldn't load the DSP.
fn mark_web_page(html: &str) -> CliResult<Option<String>> {
    if html.contains("name=\"nova-web\"") {
        return Ok(None);
    }
    let lower = html.to_ascii_lowercase();
    let head = lower
        .match_indices("<head")
        .find(|(at, _)| {
            matches!(
                lower.as_bytes().get(at + 5),
                Some(b'>' | b' ' | b'\t' | b'\n' | b'\r')
            )
        })
        .and_then(|(at, _)| lower[at..].find('>').map(|end| at + end + 1));
    let Some(insert) = head else {
        return Err(CliError::new(
            ErrorCode::BuildFailed,
            "index.html has no <head> tag for the nova-web meta tag",
        ));
    };
    let mut marked = String::with_capacity(html.len() + WEB_META.len() + 8);
    marked.push_str(&html[..insert]);
    marked.push_str("\n    ");
    marked.push_str(WEB_META);
    marked.push_str(&html[insert..]);
    Ok(Some(marked))
}

fn require_wasm_target() -> CliResult<()> {
    // Without rustup (a distro toolchain), let cargo report a missing target.
    let installed = nova_build_ops::installed_rust_targets()
        .is_none_or(|targets| targets.iter().any(|target| target == WASM_TARGET));
    if installed {
        Ok(())
    } else {
        Err(CliError::new(
            ErrorCode::ToolMissing,
            format!(
                "the {WASM_TARGET} target isn't installed: run `rustup target add {WASM_TARGET}`"
            ),
        ))
    }
}

/// Shrinks the module with Binaryen's wasm-opt when it's installed (optional).
fn optimize(wasm: &Path) -> bool {
    let Ok(status) = Command::new("wasm-opt")
        .arg("-O3")
        .arg(wasm)
        .arg("-o")
        .arg(wasm)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    else {
        return false;
    };
    status.success()
}

/// Refuses an output folder that vite's `--emptyOutDir` would wipe: an existing,
/// non-empty folder that isn't an earlier web build (no `nova-web.json`). `--out .` must
/// never delete a project.
fn check_out_dir(out: &Path) -> CliResult<()> {
    let Ok(mut entries) = std::fs::read_dir(out) else {
        // Missing (vite creates it), or a file vite will fail on with its own message.
        return Ok(());
    };
    if entries.next().is_none() || out.join("nova-web.json").is_file() {
        return Ok(());
    }
    Err(CliError::new(
        ErrorCode::Usage,
        format!(
            "--out {}: the folder isn't empty and isn't an earlier web build (no nova-web.json); the build empties it first, so pick a new or empty folder",
            out.display()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::{WebRequest, build, check_out_dir, mark_web_page, wam_descriptor, wam_version};
    use crate::errors::ErrorCode;

    #[test]
    fn out_dir_refuses_a_folder_that_is_not_a_web_build() {
        let dir = std::env::temp_dir().join(format!("nova-web-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // Missing and empty folders are fine.
        assert!(check_out_dir(&dir).is_ok());
        std::fs::create_dir_all(&dir).unwrap();
        assert!(check_out_dir(&dir).is_ok());
        // Someone's files: refused.
        std::fs::write(dir.join("Cargo.toml"), "").unwrap();
        let error = check_out_dir(&dir).unwrap_err();
        assert_eq!(error.code, crate::errors::ErrorCode::Usage);
        // The build itself refuses it, before it runs anything, and leaves it alone.
        let refused = build(&WebRequest {
            root: &dir,
            package: "nova_gain",
            plugin_id: "com.example.gain",
            gui: &dir,
            out: &dir,
            input: None,
            toolbar: true,
            wam: false,
            quiet_stdout: true,
        })
        .unwrap_err();
        assert_eq!(refused.code, crate::errors::ErrorCode::Usage);
        assert!(dir.join("Cargo.toml").is_file());
        // An earlier web build: rebuilt in place.
        std::fs::write(dir.join("nova-web.json"), "{}").unwrap();
        assert!(check_out_dir(&dir).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_wam_descriptor_names_the_plugin_and_its_version() {
        assert_eq!(
            wam_descriptor("com.freqlab.nova-gain", "1.2.3"),
            serde_json::json!({
                "identifier": "com.freqlab.nova-gain",
                "version": "1.2.3",
                "apiVersion": "2.0.0",
                "entry": "wam.js",
                "gui": "index.html",
            })
        );
    }

    #[test]
    fn the_wam_version_is_the_plugin_crate_s_and_never_made_up() {
        let dir = std::env::temp_dir().join(format!("nova-wam-version-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src-plugin")).unwrap();
        let gui = dir.join("src-gui");
        let cargo = dir.join("src-plugin/Cargo.toml");

        let missing = wam_version(&gui).unwrap_err();
        assert_eq!(missing.code, ErrorCode::ManifestInvalid);
        assert!(
            missing.message.contains("Cargo.toml") && missing.message.contains("failed to read"),
            "the cause is kept: {}",
            missing.message
        );

        std::fs::write(&cargo, "[package]\nname = \"gain\"\nversion = \"1.2.3\"\n").unwrap();
        assert_eq!(wam_version(&gui).unwrap(), "1.2.3");

        std::fs::write(
            &cargo,
            "[package]\nname = \"gain\"\nversion.workspace = true\n",
        )
        .unwrap();
        // Inherited: read from the workspace's `[workspace.package]`, and an error that
        // says so when there is no workspace.
        let orphan = wam_version(&gui).unwrap_err();
        assert_eq!(orphan.code, ErrorCode::ManifestInvalid);
        assert!(
            orphan.message.contains("has a [workspace]"),
            "{}",
            orphan.message
        );
        std::fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"src-plugin\"]\n\n[workspace.package]\nversion = \"2.0.0\"\n",
        )
        .unwrap();
        assert_eq!(wam_version(&gui).unwrap(), "2.0.0");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_meta_tag_goes_into_any_head_tag() {
        let marked = mark_web_page("<html><HEAD lang=\"en\"><title>x</title></HEAD></html>")
            .unwrap()
            .unwrap();
        assert!(marked.starts_with("<html><HEAD lang=\"en\">\n    <meta name=\"nova-web\""));
        assert!(mark_web_page(&marked).unwrap().is_none(), "added once");
        // <header> isn't <head>.
        assert!(mark_web_page("<body><header></header></body>").is_err());
    }
}
