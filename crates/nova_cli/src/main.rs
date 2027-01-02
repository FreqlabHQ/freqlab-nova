//! `nova`: create, run, build, validate and package Freqlab Nova plugins.
//!
//! Every command takes `--json`. In JSON mode stdout carries exactly one JSON document
//! (`{"schema": "nova-cli/1", "command", "ok", "result" | "error"}`) and everything else,
//! including the output of cargo, pnpm and the validators, goes to stderr. Errors carry a
//! stable `code` and exit status (`nova errors`).

#![forbid(unsafe_code)]
#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a command-line tool: the terminal is its output"
)]
#![allow(
    rustdoc::invalid_html_tags,
    reason = "argument doc comments are `--help` text, where placeholders like <vendor> read as intended; rustdoc would take them for HTML tags"
)]

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

use clap::{Parser, Subcommand};
use nova_cli::errors::{CliError, CliResult, ErrorCode, classify};
use nova_cli::new::{Kind, NewOptions, RackVariant, UiOption};
use nova_cli::project::nova_home;
use nova_cli::tasks;
use serde::Serialize;
use serde_json::{Value, json};

mod commands;

use commands::packages::{PluginPackage, task_config};

const SCHEMA: &str = "nova-cli/1";

#[derive(Debug, Parser)]
#[command(
    name = "nova",
    version,
    about = "Create, run, build, validate and package Freqlab Nova plugins."
)]
struct Cli {
    /// Machine-readable output: one JSON document on stdout, logs on stderr.
    #[arg(long, global = true)]
    json: bool,
    /// The project to act on (default: the workspace at or above the current directory).
    #[arg(long, global = true, value_name = "DIR")]
    project: Option<PathBuf>,
    /// Where the child process `--json` runs the work in writes its result. An argument,
    /// not an environment variable, so a `nova` started further down (by a script, a
    /// build step) doesn't take it for its own.
    #[arg(long, global = true, hide = true, value_name = "FILE")]
    result_file: Option<PathBuf>,
    #[command(subcommand)]
    command: NovaCommand,
}

#[derive(Debug, Subcommand)]
enum NovaCommand {
    /// Create a project: src-plugin (Rust DSP, plugin.toml) and src-gui (React editor).
    New {
        /// Directory to create; its name becomes the plugin's name.
        path: PathBuf,
        /// Display name (default: from the directory name).
        #[arg(long)]
        name: Option<String>,
        /// What to make: an effect, an instrument, or a rack (a plugin that hosts plugins).
        #[arg(long, value_enum, default_value = "effect")]
        kind: Kind,
        /// Editor: dom (HTML/CSS/SVG), r3f-hybrid (scene + DOM controls) or r3f-full (web
        /// editors), native (your own view: AppKit, Win32, X11 or a toolkit), or none. A
        /// rack's editor is always dom.
        #[arg(long, value_enum, default_value = "dom")]
        ui: UiOption,
        /// Your company, for the plugin ID and AU manufacturer code.
        #[arg(long, default_value = "My Company")]
        vendor: String,
        /// Reverse-DNS plugin ID (default: com.<vendor>.<name>).
        #[arg(long)]
        id: Option<String>,
        /// With `--kind rack`: effect (stereo or mono, a sidechain; the default), surround
        /// (any speaker or ambisonic layout, in and out apart) or note-effect (MIDI, no
        /// audio).
        #[arg(long, value_enum)]
        rack_variant: Option<RackVariant>,
        /// Skip `pnpm install` (the editor won't build until you run it).
        #[arg(long)]
        no_install: bool,
    },
    /// The editor in a browser: mock parameters, recorded signals, Vite hot reload.
    Dev {
        #[command(flatten)]
        package: tasks::PackageArg,
        /// Open the browser.
        #[arg(long)]
        open: bool,
        /// Also rebuild the plugin library when src-plugin changes, so a debug build open
        /// in a DAW hot-reloads its DSP (install it first with `nova install`).
        #[arg(long)]
        hot: bool,
        /// With `--hot`: the cargo features the debug build was made with (`nova build
        /// --features`), comma-separated.
        #[arg(long, value_delimiter = ',', requires = "hot")]
        features: Vec<String>,
    },
    /// Replay a recording in the browser mode.
    Replay {
        /// A recording made with `nova record`.
        recording: PathBuf,
        #[command(flatten)]
        package: tasks::PackageArg,
        /// Open the browser.
        #[arg(long)]
        open: bool,
    },
    // The build tasks shared with `cargo xtask`: each one's summary is the doc comment of
    // its arguments.
    Build(tasks::BuildArgs),
    Validate(tasks::ValidateArgs),
    Install(tasks::InstallArgs),
    Uninstall(tasks::UninstallArgs),
    Codegen(tasks::CodegenArgs),
    Launch(tasks::LaunchArgs),
    Clean(tasks::CleanArgs),
    /// Release bundles for users: universal binaries (macOS), third-party notices, signing
    /// and notarization when configured (the environment variables in docs/cli.md), and an
    /// installer.
    Bundle {
        #[command(flatten)]
        package: tasks::PackageArg,
        /// Build for this machine's architecture only (macOS builds universal by default).
        #[arg(long)]
        native: bool,
        /// Skip the .pkg / Inno Setup installer.
        #[arg(long)]
        no_installer: bool,
        /// Also export DAW files into the bundle's `presets/` folder (as `nova export`:
        /// vst3, au, reaper, ableton, nks, lv2 or all, comma-separated).
        #[arg(long, value_name = "KINDS", value_delimiter = ',')]
        export: Vec<String>,
        /// Also keep the release binaries' debug symbols for crash reports (.dSYM, .debug or
        /// .pdb), in a folder beside the bundle that the installer leaves out.
        #[arg(long)]
        symbols: bool,
    },
    /// DAW files from plugin.toml's pages and the factory presets: .vstpreset (MediaBay),
    /// .aupreset, REAPER FX chains, Ableton Racks (from Live-saved templates), an
    /// NKS-ready bundle and an LV2 preset bundle.
    Export {
        /// vst3, au, reaper, ableton, nks, lv2 or all (repeat, or separate with commas).
        #[arg(required = true, value_name = "KIND")]
        kinds: Vec<String>,
        #[command(flatten)]
        package: tasks::PackageArg,
        /// Output folder (default: the package's nova/export folder under target/).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Record signals and parameter changes from a running debug build.
    Record {
        #[command(flatten)]
        package: tasks::PackageArg,
        /// Seconds to record.
        #[arg(long, default_value_t = 10.0)]
        seconds: f64,
        /// Output file (default: src-gui/public/recordings/<timestamp>.json).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Render audio through the built CLAP plugin, offline.
    Render {
        #[command(flatten)]
        package: tasks::PackageArg,
        /// Input WAV (effects).
        #[arg(long)]
        input: Option<PathBuf>,
        /// Notes as JSON ([{"time": seconds, "key": 60, "velocity": 0.8, "length": seconds}])
        /// or a Standard MIDI File (.mid: its notes, through its tempo map).
        #[arg(long)]
        notes: Option<PathBuf>,
        /// Seconds to render (default: the input's length, or 4).
        #[arg(long)]
        seconds: Option<f64>,
        /// The WAV file to write.
        #[arg(long)]
        out: PathBuf,
        /// Render the release build instead of the debug build.
        #[arg(long)]
        release: bool,
        /// Set a parameter before rendering, as typed in a host: `--param cutoff=2kHz`
        /// (repeatable; units and choice names are read by the plugin).
        #[arg(long = "param", value_name = "KEY=VALUE")]
        params: Vec<String>,
        /// Load a factory preset (its presets/*.json name) or a .novapreset file first.
        #[arg(long)]
        preset: Option<String>,
        /// Render the bundle as it is. By default `render` first rebuilds the CLAP bundle
        /// when it's missing or older than src-plugin/, so it never renders stale code.
        #[arg(long)]
        no_build: bool,
    },
    /// The plugin as Nova reads plugin.toml: parameter IDs, ranges and defaults, signals,
    /// buses, layouts, presets.
    Inspect {
        #[command(flatten)]
        package: tasks::PackageArg,
    },
    /// The fast loop: regenerate bindings, run the plugin's tests, typecheck the editor
    /// (no validators; `nova validate` for those).
    Check {
        #[command(flatten)]
        package: tasks::PackageArg,
    },
    /// A web page that runs the plugin in a browser: the DSP as WebAssembly in an
    /// AudioWorklet, with the plugin's own editor. Static files; host them anywhere.
    Web {
        #[command(flatten)]
        package: tasks::PackageArg,
        /// Output folder (default: target/web/<package>).
        #[arg(long)]
        out: Option<PathBuf>,
        /// An audio file effects loop through by default (WAV, MP3, OGG, FLAC...).
        #[arg(long)]
        input: Option<PathBuf>,
        /// Leave out the input/MIDI toolbar (when the page around it provides controls).
        #[arg(long)]
        no_toolbar: bool,
        /// Serve the folder on http://127.0.0.1:4173 afterwards (until interrupted).
        #[arg(long)]
        serve: bool,
        /// Also package a WebAudioModule (WAM 2.0): wam.js (the module, default export)
        /// and descriptor.json, using the same plugin.wasm, with the editor as its GUI.
        #[arg(long)]
        wam: bool,
    },
    /// Whether this machine has what Nova needs.
    Doctor,
    /// List the stable error codes.
    Errors,
}

impl NovaCommand {
    fn name(&self) -> &'static str {
        match self {
            Self::New { .. } => "new",
            Self::Dev { .. } => "dev",
            Self::Replay { .. } => "replay",
            Self::Build(_) => "build",
            Self::Validate(_) => "validate",
            Self::Install(_) => "install",
            Self::Uninstall(_) => "uninstall",
            Self::Codegen(_) => "codegen",
            Self::Launch(_) => "launch",
            Self::Clean(_) => "clean",
            Self::Bundle { .. } => "bundle",
            Self::Export { .. } => "export",
            Self::Record { .. } => "record",
            Self::Render { .. } => "render",
            Self::Inspect { .. } => "inspect",
            Self::Check { .. } => "check",
            Self::Web { .. } => "web",
            Self::Doctor => "doctor",
            Self::Errors => "errors",
        }
    }

    /// Commands whose tools print to stdout; in JSON mode they run in a child process
    /// with stdout sent to stderr.
    fn is_noisy(&self) -> bool {
        !matches!(
            self,
            Self::Errors
                | Self::Dev { .. }
                | Self::Web { serve: true, .. }
                | Self::Replay { .. }
                | Self::Record { .. }
                | Self::Inspect { .. }
                | Self::Doctor
        )
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let wants_json = std::env::args_os().any(|arg| arg == "--json");
            if wants_json && !error.use_stderr() {
                // --help / --version: print them as text even in JSON mode.
                let _ = error.print();
                return ExitCode::SUCCESS;
            }
            if wants_json {
                print_json(&envelope(
                    "",
                    Err(&CliError::new(ErrorCode::Usage, error.to_string())),
                ));
                return ExitCode::from(ErrorCode::Usage.exit_status() as u8);
            }
            let _ = error.print();
            return ExitCode::from(if error.use_stderr() {
                ErrorCode::Usage.exit_status() as u8
            } else {
                0
            });
        }
    };
    let command = cli.command.name();
    // Long-running servers announce themselves on stdout when they start (one JSON line).
    let announces = matches!(
        cli.command,
        NovaCommand::Dev { .. } | NovaCommand::Replay { .. } | NovaCommand::Web { serve: true, .. }
    );
    if cli.json && cli.result_file.is_none() && cli.command.is_noisy() {
        return run_json_child(command);
    }

    let outcome = run(&cli);
    if let Some(path) = &cli.result_file {
        // The parent prints the envelope; this process only reports it. A result that
        // can't be written is lost whatever the command did, so this run fails.
        let document = envelope(command, outcome.as_ref()).to_string();
        if let Err(error) = std::fs::write(path, document) {
            eprintln!(
                "error[{}]: cannot write the result to {}: {error}",
                ErrorCode::Io.name(),
                path.display()
            );
            return ExitCode::from(ErrorCode::Io.exit_status() as u8);
        }
    } else if cli.json {
        // dev, replay and web --serve announced themselves when the server started.
        if outcome.is_err() || !announces {
            print_json(&envelope(command, outcome.as_ref()));
        }
    } else {
        match &outcome {
            Ok(result) => print_human(command, result),
            Err(error) => eprintln!("error[{}]: {}", error.code.name(), error.message),
        }
    }
    match outcome {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => ExitCode::from(error.code.exit_status() as u8),
    }
}

/// Runs this same command line (without --json) in a child whose stdout goes to our
/// stderr, then prints the result it wrote.
fn run_json_child(command: &str) -> ExitCode {
    let result_file = std::env::temp_dir().join(format!(
        "nova-cli-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos())
    ));
    // Created here, exclusively (no existing file or symlink is followed); the child
    // truncates and writes it.
    if std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&result_file)
        .is_err()
    {
        let error = CliError::new(
            ErrorCode::Io,
            format!("cannot create {}", result_file.display()),
        );
        print_json(&envelope(command, Err(&error)));
        return ExitCode::from(ErrorCode::Io.exit_status() as u8);
    }
    let args: Vec<OsString> = std::env::args_os()
        .skip(1)
        .filter(|arg| arg != "--json")
        .collect();
    let status = std::env::current_exe().and_then(|exe| {
        Command::new(exe)
            .arg("--result-file")
            .arg(&result_file)
            .args(&args)
            .stdout(Stdio::from(std::io::stderr()))
            .status()
    });
    let written = std::fs::read_to_string(&result_file).ok();
    let _ = std::fs::remove_file(&result_file);
    match (
        status,
        written.and_then(|text| serde_json::from_str::<Value>(&text).ok()),
    ) {
        (Ok(status), Some(document)) => {
            print_json(&document);
            ExitCode::from(status.code().unwrap_or(ErrorCode::Internal.exit_status()) as u8)
        }
        (status, _) => {
            // A child that couldn't write its result said why and left with that status.
            let io = ErrorCode::Io.exit_status();
            let code = match &status {
                Ok(status) if status.code() == Some(io) => ErrorCode::Io,
                _ => ErrorCode::Internal,
            };
            let error = CliError::new(
                code,
                format!("the command ended without a result ({status:?})"),
            );
            print_json(&envelope(command, Err(&error)));
            ExitCode::from(code.exit_status() as u8)
        }
    }
}

fn envelope(command: &str, outcome: Result<&Value, &CliError>) -> Value {
    match outcome {
        Ok(result) => json!({ "schema": SCHEMA, "command": command, "ok": true, "result": result }),
        // A failure that still has data (doctor's checks) carries it in `result` too.
        Err(error) if error.result.is_some() => json!({
            "schema": SCHEMA,
            "command": command,
            "ok": false,
            "result": error.result,
            "error": {
                "code": error.code,
                "exit": error.code.exit_status(),
                "message": error.message,
                "details": error.details,
            },
        }),
        Err(error) => json!({
            "schema": SCHEMA,
            "command": command,
            "ok": false,
            "error": {
                "code": error.code,
                "exit": error.code.exit_status(),
                "message": error.message,
                "details": error.details,
            },
        }),
    }
}

/// Prints the one-line start announcement of a command that then runs until interrupted
/// (`dev`, `replay`, `web --serve`), in JSON mode.
pub(crate) fn announce(command: &str, result: &impl Serialize) {
    match serde_json::to_value(result) {
        Ok(result) => print_json(&envelope(command, Ok(&result))),
        Err(error) => eprintln!("error: {command}: {error}"),
    }
}

/// A command's typed result as the document's `result`.
fn done(result: impl Serialize) -> CliResult<Value> {
    serde_json::to_value(result)
        .map_err(|error| CliError::new(ErrorCode::Internal, error.to_string()))
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

fn print_human(command: &str, result: &Value) {
    if let Some(text) = result.get("summary").and_then(Value::as_str) {
        println!("{text}");
    } else if command == "errors"
        && let Some(codes) = result.get("codes").and_then(Value::as_array)
    {
        for code in codes {
            println!(
                "{:>3}  {:<22} {}",
                code["exit"],
                code["code"].as_str().unwrap_or_default(),
                code["summary"].as_str().unwrap_or_default()
            );
        }
    }
}

fn run(cli: &Cli) -> CliResult<Value> {
    let start = cli.project.clone().unwrap_or_else(|| PathBuf::from("."));
    match &cli.command {
        NovaCommand::Errors => Ok(json!({
            "codes": ErrorCode::ALL.iter().map(|code| json!({
                "code": code,
                "exit": code.exit_status(),
                "summary": code.summary(),
            })).collect::<Vec<_>>(),
        })),
        NovaCommand::Inspect { package } => {
            let config = task_config(&start)?;
            let plugin = PluginPackage::select(&config, package.name())?;
            nova_cli::inspect::inspect(&plugin.root)
        }
        NovaCommand::Doctor => {
            let report = nova_cli::doctor::doctor(nova_home().ok().as_deref());
            if report.ok {
                return done(report);
            }
            // The checks stay in the document (`result`), so a JSON caller sees every gap.
            Err(CliError::new(
                ErrorCode::ToolMissing,
                format!("missing: {}\n{}", report.missing.join(", "), report.summary),
            )
            .with_result(done(report)?))
        }
        NovaCommand::Check { package } => done(commands::check::check(
            &task_config(&start)?,
            package.name(),
        )?),
        NovaCommand::New {
            path,
            name,
            kind,
            ui,
            vendor,
            id,
            rack_variant,
            no_install,
        } => {
            let options = NewOptions {
                path: path.clone(),
                name: name.clone(),
                kind: *kind,
                ui: *ui,
                vendor: vendor.clone(),
                id: id.clone(),
                rack_variant: *rack_variant,
            };
            done(commands::new::create(&options, *no_install)?)
        }
        NovaCommand::Build(args) => {
            let config = task_config(&start)?;
            tasks::run(&config, tasks::Command::Build(args.clone()))
                .map_err(|error| classify(ErrorCode::BuildFailed, error))?;
            Ok(artifacts_result(&config, "build finished"))
        }
        NovaCommand::Validate(args) => {
            let config = task_config(&start)?;
            let tasks::Validation { reports, outcome } = tasks::validate(&config, args.clone());
            match outcome {
                Ok(()) => {
                    let mut result = artifacts_result(&config, "every validator passed");
                    result["reports"] = json!(reports);
                    Ok(result)
                }
                Err(error) => {
                    let mut error = classify(ErrorCode::ValidationFailed, error);
                    if !reports.is_empty() {
                        error.message.push_str(&format!(
                            " (report: {})",
                            reports
                                .iter()
                                .map(|path| path.display().to_string())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                    Err(error)
                }
            }
        }
        NovaCommand::Install(args) => {
            run_task(
                &start,
                tasks::Command::Install(args.clone()),
                ErrorCode::InstallFailed,
            )?;
            Ok(json!({ "summary": "installed" }))
        }
        NovaCommand::Uninstall(args) => {
            run_task(
                &start,
                tasks::Command::Uninstall(args.clone()),
                ErrorCode::InstallFailed,
            )?;
            Ok(json!({ "summary": "uninstalled" }))
        }
        NovaCommand::Codegen(args) => {
            let config = task_config(&start)?;
            if args.all() {
                return done(commands::bindings::sync_all(
                    &config,
                    args.selected_package(),
                )?);
            }
            let plugin = PluginPackage::select(&config, args.selected_package())?;
            done(commands::bindings::sync(&plugin.root)?)
        }
        NovaCommand::Launch(args) => {
            run_task(
                &start,
                tasks::Command::Launch(args.clone()),
                ErrorCode::BuildFailed,
            )?;
            Ok(json!({ "summary": "launched" }))
        }
        NovaCommand::Clean(args) => {
            run_task(&start, tasks::Command::Clean(args.clone()), ErrorCode::Io)?;
            Ok(json!({ "summary": "cleaned" }))
        }
        NovaCommand::Dev {
            package,
            open,
            hot,
            features,
        } => {
            let config = task_config(&start)?;
            let plugin = PluginPackage::select(&config, package.name())?;
            let gui = plugin.gui_dir()?;
            if *hot {
                commands::dev::spawn_dsp_rebuilds(
                    &config,
                    &plugin.package,
                    plugin.root.join("src-plugin"),
                    features.clone(),
                )?;
            }
            commands::dev::serve(&gui, None, *open, cli.json)
        }
        NovaCommand::Web {
            package,
            out,
            input,
            no_toolbar,
            serve,
            wam,
        } => done(commands::web::web(
            &task_config(&start)?,
            &commands::web::WebOptions {
                package: package.name(),
                out: out.as_deref(),
                input: input.as_deref(),
                toolbar: !*no_toolbar,
                serve: *serve,
                wam: *wam,
                json_mode: cli.json,
            },
        )?),
        NovaCommand::Replay {
            recording,
            package,
            open,
        } => {
            let config = task_config(&start)?;
            let gui = PluginPackage::select(&config, package.name())?.gui_dir()?;
            let name = commands::dev::install_recording(recording, &gui)?;
            commands::dev::serve(&gui, Some(&name), *open, cli.json)
        }
        NovaCommand::Render {
            package,
            input,
            notes,
            seconds,
            out,
            release,
            params,
            preset,
            no_build,
        } => done(commands::render::render(
            &task_config(&start)?,
            &commands::render::RenderOptions {
                package: package.name(),
                input: input.as_deref(),
                notes: notes.as_deref(),
                seconds: *seconds,
                out,
                release: *release,
                params,
                preset: preset.as_deref(),
                no_build: *no_build,
            },
        )?),
        NovaCommand::Record {
            package,
            seconds,
            out,
        } => {
            let config = task_config(&start)?;
            let plugin = PluginPackage::select(&config, package.name())?;
            commands::record::record(&plugin, *seconds, out.as_deref())
        }
        NovaCommand::Bundle {
            package,
            native,
            no_installer,
            export,
            symbols,
        } => done(commands::bundle::bundle(
            &task_config(&start)?,
            package.name(),
            *native,
            !*no_installer,
            export,
            *symbols,
        )?),
        NovaCommand::Export {
            kinds,
            package,
            out,
        } => {
            let config = task_config(&start)?;
            let plugin = PluginPackage::select(&config, package.name())?;
            let out = out.clone().unwrap_or_else(|| {
                nova_build_ops::cargo_target_dir(&config.root)
                    .join(&config.target_namespace)
                    .join(&plugin.namespace)
                    .join("nova/export")
            });
            done(nova_cli::export::export(&plugin.root, kinds, &out)?)
        }
    }
}

/// Runs a build task command for the project at `start`; an untyped failure gets `code`.
fn run_task(start: &std::path::Path, command: tasks::Command, code: ErrorCode) -> CliResult<()> {
    tasks::run(&task_config(start)?, command).map_err(|error| classify(code, error))
}

fn artifacts_result(config: &nova_build_ops::BuildConfig, summary: &str) -> Value {
    let target = nova_build_ops::cargo_target_dir(&config.root);
    json!({
        "summary": summary,
        "artifacts": target.join(&config.target_namespace),
    })
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    /// Every command has a summary and every flag a description, at every level.
    fn assert_documented(command: &clap::Command, path: &str) {
        for argument in command.get_arguments() {
            assert!(
                argument.is_hide_set() || argument.get_help().is_some(),
                "`{path}`: --{} has no help text",
                argument.get_id()
            );
        }
        for subcommand in command.get_subcommands() {
            let path = format!("{path} {}", subcommand.get_name());
            let about = subcommand.get_about().map(ToString::to_string);
            assert!(
                about.as_deref().is_some_and(|about| !about.is_empty()),
                "`{path}` has no summary"
            );
            assert_documented(subcommand, &path);
        }
    }

    #[test]
    fn every_command_and_flag_has_help() {
        Cli::command().debug_assert();
        assert_documented(&Cli::command(), "nova");
    }

    #[test]
    fn a_shared_flag_reads_the_same_on_every_command() {
        let cli = Cli::command();
        let help = |command: &str, flag: &str| {
            cli.find_subcommand(command)
                .and_then(|command| {
                    command
                        .get_arguments()
                        .find(|argument| argument.get_long() == Some(flag))
                })
                .and_then(|argument| argument.get_help())
                .map(ToString::to_string)
                .unwrap_or_else(|| panic!("{command} --{flag}"))
        };
        for command in ["install", "uninstall", "validate", "clean", "codegen"] {
            assert_eq!(
                help(command, "package"),
                help("build", "package"),
                "{command}"
            );
            assert_eq!(help(command, "all"), help("build", "all"), "{command}");
        }
        for command in ["install", "validate", "launch"] {
            assert_eq!(
                help(command, "backend"),
                help("build", "backend"),
                "{command}"
            );
        }
        assert_eq!(
            help("install", "release"),
            "Install the release build (default: the debug build)"
        );
        assert_eq!(
            help("uninstall", "dry-run"),
            "List what would be removed without removing it"
        );
    }
}
