//! `nova web`: the plugin as a web page, and `--serve` to preview it.

use std::path::{Path, PathBuf};

use nova_build_ops::BuildConfig;
use nova_cli::errors::{CliResult, ErrorCode};
use nova_cli::process::run_tool;
use nova_cli::web::{WebBuild, WebRequest};

use super::packages::PluginPackage;
use crate::announce;

pub(crate) struct WebOptions<'a> {
    pub(crate) package: Option<&'a str>,
    pub(crate) out: Option<&'a Path>,
    pub(crate) input: Option<&'a Path>,
    pub(crate) toolbar: bool,
    pub(crate) serve: bool,
    pub(crate) wam: bool,
    pub(crate) json_mode: bool,
}

pub(crate) fn web(config: &BuildConfig, options: &WebOptions<'_>) -> CliResult<WebBuild> {
    let plugin = PluginPackage::select(config, options.package)?;
    let gui = plugin.gui_dir()?;
    let out = out_dir(&config.root, &plugin.package, options.out)?;
    let build = nova_cli::web::build(&WebRequest {
        root: &config.root,
        package: &plugin.package,
        plugin_id: &plugin.id,
        gui: &gui,
        out: &out,
        input: options.input,
        toolbar: options.toolbar,
        wam: options.wam,
        quiet_stdout: options.json_mode,
    })?;
    if options.serve {
        return serve(&gui, options.json_mode, build);
    }
    Ok(build)
}

/// Where the page is built: `--out`, else `target/web/<package>`. Absolute, because the
/// build and the preview server both run in the editor's folder, where a relative
/// `--out` would name another place than it does in the user's shell.
fn out_dir(root: &Path, package: &str, out: Option<&Path>) -> CliResult<PathBuf> {
    let Some(out) = out else {
        return Ok(nova_build_ops::cargo_target_dir(root)
            .join("web")
            .join(package));
    };
    Ok(std::path::absolute(out)?)
}

/// The port Vite's preview server serves the web build on.
const PREVIEW_PORT: u16 = 4173;

/// Serves the built folder with Vite's preview server until interrupted. In JSON mode
/// the build result (with `url` and `running`) is announced as one JSON line when the
/// server starts, like `dev`; a server that fails (its port taken) is an error.
fn serve(gui: &Path, json_mode: bool, mut build: WebBuild) -> CliResult<WebBuild> {
    let url = format!("http://127.0.0.1:{PREVIEW_PORT}/");
    if !json_mode {
        eprintln!("Web build: {url}  (Ctrl-C to stop)");
    }
    build.url = Some(url);
    if json_mode {
        build.running = Some(true);
        announce("web", &build);
    }
    run_tool(
        nova_build_ops::tool_command("pnpm")
            .args(["exec", "vite", "preview", "--host", "127.0.0.1"])
            .arg("--port")
            .arg(PREVIEW_PORT.to_string())
            .args(["--strictPort", "--outDir"])
            .arg(&build.out)
            .current_dir(gui),
        "the preview server",
        ErrorCode::BuildFailed,
        json_mode,
    )
    .map_err(|mut error| {
        if error.code == ErrorCode::BuildFailed {
            error
                .message
                .push_str(&format!("; is port {PREVIEW_PORT} already in use?"));
        }
        error
    })?;
    build.running = Some(false);
    build.summary = "preview server stopped".to_string();
    Ok(build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_out_is_resolved_against_the_working_directory_once() {
        let root = Path::new("/project");
        let name = format!("nova-web-relative-out-{}", std::process::id());
        let here = std::env::current_dir().unwrap();
        // What the build writes to and the preview server is given: the same folder,
        // whichever folder each of them runs in.
        assert_eq!(
            out_dir(root, "gain", Some(Path::new(&name))).unwrap(),
            here.join(&name)
        );
        assert_eq!(
            out_dir(root, "gain", Some(&here.join(&name))).unwrap(),
            here.join(&name)
        );
    }
}
