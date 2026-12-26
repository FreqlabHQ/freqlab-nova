//! The steps, in the order they run.

use super::runner::{Outcome, StepResult, StepRun, Stop};

pub(crate) struct Step {
    pub(crate) name: &'static str,
    pub(crate) about: &'static str,
    pub(crate) run: fn(&mut StepRun) -> Outcome,
}

pub(crate) const STEPS: &[Step] = &[
    Step {
        name: "fmt",
        about: "rustfmt over every Nova package",
        run: |run| fmt(run).into(),
    },
    Step {
        name: "quality",
        about: "repository quality rules (cargo xtask quality)",
        run: |run| quality(run).into(),
    },
    Step {
        name: "msrv",
        about: "the pinned toolchain is the declared minimum Rust version",
        run: |run| msrv(run).into(),
    },
    Step {
        name: "machete",
        about: "no unused dependencies (cargo-machete)",
        run: |run| machete(run).into(),
    },
    Step {
        name: "clippy",
        about: "clippy over the workspace, warnings denied",
        run: |run| clippy(run).into(),
    },
    Step {
        name: "clippy-windows",
        about: "clippy for x86_64-pc-windows-msvc from another host (local only)",
        run: |run| clippy_windows(run).into(),
    },
    Step {
        name: "clippy-asio",
        about: "clippy over the standalone with ASIO (Windows only)",
        run: |run| clippy_asio(run).into(),
    },
    Step {
        name: "tests",
        about: "workspace tests",
        run: |run| tests(run).into(),
    },
    Step {
        name: "runtime-tests",
        about: "nova_plugin's tests without the workspace's unified features",
        run: |run| run.cargo(&["test", "--locked", "-p", "nova_plugin"]).into(),
    },
    Step {
        name: "codec-tests",
        about: "nova_audio_io's tests with every codec feature",
        run: |run| {
            run.cargo(&["test", "--locked", "-p", "nova_audio_io", "--all-features"])
                .into()
        },
    },
    Step {
        name: "no-webview",
        about: "plugins without a web editor don't depend on the WebView",
        run: |run| no_webview(run).into(),
    },
    Step {
        name: "docs",
        about: "rustdoc for every library crate, warnings denied",
        run: |run| docs(run).into(),
    },
    Step {
        name: "docs-rs",
        about: "rustdoc as docs.rs runs it, for the crates that say how (local only, nightly)",
        run: |run| docs_rs(run).into(),
    },
    Step {
        name: "features",
        about: "feature sets the workspace build leaves out",
        run: |run| features(run).into(),
    },
    Step {
        name: "hosting-no-vst3",
        about: "clippy over plugin hosting without VST3, as a host that doesn't ask for it builds",
        run: |run| hosting_without_vst3(run).into(),
    },
    Step {
        name: "fuzz",
        about: "every fuzz target briefly, and its checked-in seeds",
        // fuzz/ is its own workspace, with its own lockfile.
        run: |run| {
            run.cargo(&["test", "--locked", "--manifest-path", "fuzz/Cargo.toml"])
                .into()
        },
    },
    Step {
        name: "wasm",
        about: "clippy over the web-build examples for wasm32-unknown-unknown",
        run: |run| wasm(run).into(),
    },
    Step {
        name: "ui-typecheck",
        about: "TypeScript over every workspace package",
        run: |run| run.command("pnpm", &["typecheck"], &[]).into(),
    },
    Step {
        name: "ui-lint",
        about: "ESLint",
        run: |run| run.command("pnpm", &["lint"], &[]).into(),
    },
    Step {
        name: "ui-format",
        about: "Prettier",
        run: |run| run.command("pnpm", &["format:check"], &[]).into(),
    },
    Step {
        name: "ui-tests",
        about: "unit tests of every workspace package",
        run: |run| run.command("pnpm", &["test"], &[]).into(),
    },
    Step {
        name: "ui-settings-page",
        about: "the standalone's committed settings page matches its source",
        run: |run| {
            let check = ["--filter", "nova-standalone-settings", "check:built"];
            run.command("pnpm", &check, &[]).into()
        },
    },
];

/// Steps `.github/workflows/ci.yml` doesn't call: its Windows runner runs `clippy` itself,
/// and `docs-rs` needs a nightly toolchain the main job doesn't install.
#[cfg(test)]
const LOCAL_ONLY: &[&str] = &["clippy-windows", "docs-rs"];

const WINDOWS_TARGET: &str = "x86_64-pc-windows-msvc";
const WASM_TARGET: &str = "wasm32-unknown-unknown";

/// The vendored wry's GTK examples don't build with `-D warnings`; wry is checked as a
/// dependency of everything else.
const CLIPPY_EXCLUDED: &str = "wry";

/// The hosting crate and its opt-in VST3 feature, whose build script compiles a C++ shim
/// against the VST3 SDK (the vst3sdk submodule) for the target.
const VST3_HOSTING: (&str, &str) = ("nova_plugin_host", "vst3");

/// The hosting crate's test-only feature (the plugin's side of a VST3 context menu). The
/// workspace's lint and tests turn it on: nothing else here compiles the code and the
/// test behind it.
const VST3_TEST_SUPPORT: [&str; 2] = ["--features", "nova_plugin_host/vst3-test-support"];

/// What hosts plugins without VST3: the hosting crate, the host kit with its rack, and
/// the example rack built on them.
const HOSTING_WITHOUT_VST3: [&str; 3] = ["nova_plugin_host", "nova_host_kit", "nova_rack"];

/// The examples the browser tests and the site build for the web.
const WEB_EXAMPLES: [&str; 5] = [
    "nova_gain",
    "nova_synth",
    "nova_arp",
    "nova_ducker",
    "nova_space_delay",
];

/// `-p <name>` for each package.
fn packages<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    names.into_iter().flat_map(|name| ["-p", name]).collect()
}

fn fmt(run: &mut StepRun) -> StepResult {
    let mut args = vec!["fmt", "--check"];
    args.extend(packages(run.workspace.nova_packages()));
    run.cargo(&args)
}

fn quality(run: &mut StepRun) -> StepResult {
    crate::quality::run(run.workspace)
        .map_err(|error| Stop::Failed(error.to_string().lines().map(str::to_string).collect()))
}

/// Every job builds with the toolchain `rust-toolchain.toml` pins, so the minimum Rust
/// version is tested as long as the two agree.
fn msrv(run: &mut StepRun) -> StepResult {
    let workspace = run.workspace;
    let pinned = std::fs::read_to_string(workspace.root.join("rust-toolchain.toml"))?;
    let channel = pinned
        .lines()
        .find_map(|line| line.strip_prefix("channel = "))
        .map(|value| value.trim().trim_matches('"'))
        .ok_or_else(|| Stop::Failed(vec!["rust-toolchain.toml names no channel".into()]))?;
    let mut failures = Vec::new();
    for (package, declared) in workspace.rust_versions() {
        match declared {
            // `1.101` declared, `1.101.0` pinned.
            Some(declared) if format!("{channel}.").starts_with(&format!("{declared}.")) => {}
            Some(declared) => failures.push(format!(
                "{package} declares rust-version {declared}; the toolchain is {channel}"
            )),
            None => failures.push(format!("{package} declares no rust-version")),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(Stop::Failed(failures))
    }
}

/// The directories that hold Nova's manifests; cargo-machete would otherwise walk into
/// vendored and untracked trees.
const MACHETE_PATHS: [&str; 4] = ["crates", "examples", "xtask", "tools/signal-bench"];

fn machete(run: &mut StepRun) -> StepResult {
    // Run by its own name: as `cargo machete` under `cargo xtask` it takes the subcommand
    // name for a path.
    if run.output("cargo-machete", &["--version"], &[]).is_err() {
        return Err(Stop::Failed(vec![
            "cargo-machete isn't installed: cargo install cargo-machete@0.9.2 --locked".into(),
        ]));
    }
    run.command("cargo-machete", &MACHETE_PATHS, &[])
}

const CLIPPY: [&str; 5] = [
    "clippy",
    "--locked",
    "--workspace",
    "--exclude",
    CLIPPY_EXCLUDED,
];
/// Warnings are errors, every lint the workspace turns on included.
const DENY_WARNINGS: [&str; 3] = ["--", "-D", "warnings"];

/// The lint arguments that end a clippy command line: over every target (tests, examples
/// and benches too) or libraries and binaries only.
fn deny_warnings(all_targets: bool) -> Vec<&'static str> {
    let mut args = Vec::new();
    if all_targets {
        args.push("--all-targets");
    }
    args.extend(DENY_WARNINGS);
    args
}

fn clippy(run: &mut StepRun) -> StepResult {
    run.cargo(&[&CLIPPY[..], &VST3_TEST_SUPPORT, &deny_warnings(true)].concat())
}

/// What the Windows runner's `clippy` would say, as far as another host can tell: every
/// target that builds without a Windows C++ compiler. That leaves out VST3 hosting and
/// the packages that turn it on; the hosting crates themselves are linted without it.
/// Libraries and binaries first, then the tests of the packages whose tests don't turn
/// it on either.
fn clippy_windows(run: &mut StepRun) -> StepResult {
    if cfg!(windows) {
        return Err(Stop::Skipped("the clippy step covers Windows here"));
    }
    let installed = run.output("rustup", &["target", "list", "--installed"], &[])?;
    if !installed.lines().any(|target| target == WINDOWS_TARGET) {
        return Err(Stop::Skipped(
            "needs `rustup target add x86_64-pc-windows-msvc`",
        ));
    }
    let workspace = run.workspace;
    for all_targets in [false, true] {
        let mut args = CLIPPY.to_vec();
        args.extend(["--target", WINDOWS_TARGET]);
        let (hosting, vst3) = VST3_HOSTING;
        for package in workspace.turning_on(hosting, vst3, all_targets) {
            args.extend(["--exclude", package]);
        }
        args.extend(deny_warnings(all_targets));
        run.cargo(&args)?;
    }
    // ASIO is Windows code behind an opt-in feature: the passes above leave it out.
    let mut args = vec!["clippy", "--locked", "--target", WINDOWS_TARGET];
    args.extend(ASIO);
    args.extend(deny_warnings(true));
    run.cargo(&args)
}

/// The standalone with ASIO, which turns on the device crate's ASIO host.
const ASIO: [&str; 4] = ["-p", "nova_standalone", "--features", "asio"];

/// ASIO is opt-in, so the workspace build leaves it out.
fn clippy_asio(run: &mut StepRun) -> StepResult {
    if !cfg!(windows) {
        return Err(Stop::Skipped("Windows only"));
    }
    let mut args = vec!["clippy", "--locked"];
    args.extend(ASIO);
    args.extend(deny_warnings(true));
    run.cargo(&args)
}

/// The workspace build has VST3 hosting on (the AAX backend's tests and the Dev Rack ask
/// for it), so nothing else compiles the hosting crates the way a host without it does:
/// with the VST3 modules, and the code that branches on them, left out.
fn hosting_without_vst3(run: &mut StepRun) -> StepResult {
    let (hosting, vst3) = VST3_HOSTING;
    let with_vst3 = run.workspace.turning_on(hosting, vst3, true);
    if let Some(package) = HOSTING_WITHOUT_VST3
        .into_iter()
        .find(|package| with_vst3.contains(package))
    {
        return Err(Stop::Failed(vec![format!(
            "{package} turns on VST3 hosting, so this step no longer builds without it"
        )]));
    }
    let mut args = vec!["clippy", "--locked"];
    args.extend(packages(HOSTING_WITHOUT_VST3));
    args.extend(["--features", "nova_host_kit/rack"]);
    args.extend(deny_warnings(true));
    run.cargo(&args)
}

fn tests(run: &mut StepRun) -> StepResult {
    let mut base = vec!["test", "--locked", "--workspace"];
    base.extend(VST3_TEST_SUPPORT);
    // wry's own tests need a display server with GTK set up; Nova's tests drive it there
    // through the editor helper instead.
    let without: &[&str] = if cfg!(target_os = "linux") {
        &[CLIPPY_EXCLUDED]
    } else {
        &[]
    };
    for package in without {
        base.extend(["--exclude", package]);
    }
    if run.excluded_tests.is_empty() {
        return run.cargo(&base);
    }

    // Cargo can't leave a test target out, so name every other one. Doc tests then need
    // their own run.
    let workspace = run.workspace;
    let mut named = base.clone();
    named.extend(["--lib", "--bins", "--examples"]);
    for target in workspace.test_targets(without, run.excluded_tests) {
        named.extend(["--test", target]);
    }
    run.cargo(&named)?;
    base.push("--doc");
    run.cargo(&base)
}

/// A plugin without a web editor builds no WebView code: neither the headless runtime nor
/// a native editor reaches wry, and its standalone app shows its settings as menus.
fn no_webview(run: &mut StepRun) -> StepResult {
    let workspace = run.workspace;
    for package in workspace.plugins_without_web_editor() {
        // A plugin reaches the runtime by its own name or through the `nova` facade.
        let standalone = if workspace.depends_on(package, "nova_plugin") {
            "nova_plugin/standalone"
        } else {
            "nova/standalone"
        };
        for features in [None, Some(standalone)] {
            let mut args = vec!["tree", "--locked", "-p", package, "-e", "normal"];
            args.extend(["--prefix", "none"]);
            if let Some(features) = features {
                args.extend(["--features", features]);
            }
            let tree = run.output("cargo", &args, &[])?;
            if tree.lines().any(|line| line.starts_with("wry ")) {
                let features = features.unwrap_or("none");
                return Err(Stop::Failed(vec![format!(
                    "{package} (features: {features}) depends on wry"
                )]));
            }
        }
    }
    Ok(())
}

fn docs(run: &mut StepRun) -> StepResult {
    let mut args = vec!["doc", "--locked", "--no-deps", "--lib"];
    args.extend(packages(run.workspace.library_crates()));
    run.command("cargo", &args, &[("RUSTDOCFLAGS", "-D warnings")])
}

/// Its own folder in the cargo target folder, so the stable `docs` step's output in `doc`
/// (which the site publishes) isn't replaced by nightly's.
const DOCS_RS_DIR: &str = "docs-rs";

/// The crates with `[package.metadata.docs.rs]` are documented as it says: on nightly, with
/// those features and `--cfg docsrs`, which turns on the `doc_cfg` labels of feature-gated
/// items. Nothing else compiles that configuration.
fn docs_rs(run: &mut StepRun) -> StepResult {
    let toolchains = run.output("rustup", &["toolchain", "list"], &[])?;
    if !toolchains.lines().any(|line| line.starts_with("nightly")) {
        return Err(Stop::Skipped("needs `rustup toolchain install nightly`"));
    }
    let workspace = run.workspace;
    let target_dir = nova_build_ops::cargo_target_dir(&workspace.root).join(DOCS_RS_DIR);
    let target_dir = target_dir.to_string_lossy();
    for (package, docs_rs) in workspace.docs_rs() {
        let features = docs_rs.features.join(",");
        let mut args = vec!["run", "nightly", "cargo", "doc", "--locked", "--no-deps"];
        args.extend(["--target-dir", &target_dir, "-p", package]);
        if !features.is_empty() {
            args.extend(["--features", &features]);
        }
        let flags = docs_rs.rustdoc_args.join(" ");
        run.command("rustup", &args, &[("RUSTDOCFLAGS", &flags)])?;
    }
    Ok(())
}

fn features(run: &mut StepRun) -> StepResult {
    const CHECKS: [&[&str]; 6] = [
        &["-p", "nova_clap_adapter", "--features", "raw-forwarding"],
        // The API crate's half alone, as feature unification can turn it on: a backend
        // that doesn't forward still builds.
        &[
            "-p",
            "nova_clap_adapter",
            "--features",
            "nova_plugin_api/raw-forwarding",
        ],
        &["-p", "nova_plugin", "--features", "editor"],
        &["-p", "nova_plugin", "--features", "native-editor"],
        // The facade alone (headless) and with everything.
        &["-p", "nova", "--no-default-features"],
        &["-p", "nova", "--features", "full"],
    ];
    for check in CHECKS {
        run.cargo(&[&["check", "--locked"], check].concat())?;
    }
    Ok(())
}

/// The web build: the runtime and the web examples compile for WebAssembly.
fn wasm(run: &mut StepRun) -> StepResult {
    let mut args = vec!["clippy", "--locked", "--target", WASM_TARGET];
    args.extend(packages(WEB_EXAMPLES));
    args.extend(deny_warnings(false));
    run.cargo(&args)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// The workflow calls every step that isn't local-only, and no step that doesn't exist.
    #[test]
    fn the_workflow_and_the_steps_agree() {
        let workflow = include_str!("../../../.github/workflows/ci.yml");
        let called: BTreeSet<&str> = workflow
            .lines()
            .filter(|line| line.contains("cargo xtask ci"))
            .filter_map(|line| line.split("--only ").nth(1))
            .flat_map(|names| names.split_whitespace().next())
            .flat_map(|names| names.split(','))
            .collect();
        let expected: BTreeSet<&str> = STEPS
            .iter()
            .map(|step| step.name)
            .filter(|name| !LOCAL_ONLY.contains(name))
            .collect();
        assert_eq!(called, expected);
    }

    #[test]
    fn the_library_only_lint_arguments_drop_all_targets_and_nothing_else() {
        let every_target = deny_warnings(true);
        assert_eq!(every_target[..4], ["--all-targets", "--", "-D", "warnings"]);
        assert_eq!(deny_warnings(false), every_target[1..]);
    }

    #[test]
    fn step_names_are_unique() {
        let names: BTreeSet<&str> = STEPS.iter().map(|step| step.name).collect();
        assert_eq!(names.len(), STEPS.len());
    }
}
