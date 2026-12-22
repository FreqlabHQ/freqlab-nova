//! The AUv3 builds (`nova build --release -t auv3`) against the native AU v2 builds of the
//! same examples: the same samples from the same input, notes and automation (bit for
//! bit), the same factory presets, and state saved by either loading in the other with the
//! same parameter values.
//!
//! Each build runs in a child process of this program, as in `au_parity`: the AUv3 is
//! instantiated by its codes, out of process, which needs its extension registered
//! (`pluginkit -a`) and no AU v2 of the same codes installed. A v3 unit's creation completes
//! through the main run loop, so this test runs without libtest's harness, on the main
//! thread. Examples whose builds aren't there print SKIP.

#![allow(
    clippy::unwrap_used,
    clippy::print_stdout,
    reason = "a test program with its own `main`: a step that fails panics, and each that \
              passes prints its name; what it uses depends on the target"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

#[cfg(target_os = "macos")]
mod au_scenarios;
#[cfg(target_os = "macos")]
mod common;

#[cfg(target_os = "macos")]
fn main() {
    macos::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("Audio Units are tested on macOS only");
}

#[cfg(target_os = "macos")]
mod macos {
    use std::path::{Path, PathBuf};

    use nova_plugin_host::au::{AuDescription, registered_components, scan_bundle, v3_components};

    use crate::au_scenarios::{
        assert_same_samples, load_values, open, render, samples, save_edited,
    };

    const TASK_ENV: &str = "NOVA_AUV3_PARITY_TASK";

    const EXAMPLES: [(&str, &str); 4] = [
        ("gain", "Nova Gain"),
        ("synth", "Nova Synth"),
        ("ducker", "Nova Ducker"),
        ("drive", "Nova Drive"),
    ];

    pub(super) fn run() {
        if let Ok(task) = std::env::var(TASK_ENV) {
            child(&task);
            return;
        }
        let mut compared = 0;
        for (project, name) in EXAMPLES {
            let Some(native) = crate::common::bundle_of(project, name, "component", true) else {
                continue;
            };
            let Some(auv3) = auv3_of(&native) else {
                continue;
            };
            compare(project, &native, &auv3);
            println!(
                "PASS {project}: the AUv3 renders, lists presets and loads state as the native AU"
            );
            compared += 1;
        }
        println!("{compared} examples compared");
    }

    fn compare(project: &str, native: &Path, auv3: &Path) {
        assert_same_samples(
            project,
            &samples(in_child("render", native, &[])),
            &samples(in_child("render", auv3, &[])),
        );
        assert_eq!(
            in_child("presets", native, &[]),
            in_child("presets", auv3, &[]),
            "{project}: factory presets"
        );
        for (from, into) in [(native, auv3), (auv3, native)] {
            let state = in_child("save", from, &[]);
            let expected = String::from_utf8(in_child("load-values", from, &state)).unwrap();
            let loaded = String::from_utf8(in_child("load-values", into, &state)).unwrap();
            assert_eq!(
                loaded,
                expected,
                "{project}: {}'s state loaded into {}",
                from.display(),
                into.display()
            );
        }
    }

    /// The registered AUv3 of a native AU bundle's codes, as an `open` spec, when it is the
    /// only component of those codes on the system.
    fn auv3_of(native: &Path) -> Option<PathBuf> {
        // Read from its Info.plist: registering the bundle would shadow the AUv3.
        let id = scan_bundle(native, false).ok()?.first()?.id.clone();
        let description = AuDescription::from_id(&id)?;
        if !v3_components()
            .iter()
            .any(|unit| unit.description == description)
        {
            println!("SKIP {id}: no AUv3 registered (nova build --release -t auv3, pluginkit -a)");
            return None;
        }
        if registered_components()
            .iter()
            .any(|unit| unit.description == description && !unit.is_v3())
        {
            println!(
                "SKIP {id}: an AU v2 of these codes is installed, so the AUv3 can't be picked"
            );
            return None;
        }
        Some(PathBuf::from(format!("auv3:{id}")))
    }

    /// Runs `task` on `spec` in a child process: `input` is handed over as a file, and what
    /// the child writes is returned.
    fn in_child(task: &str, spec: &Path, input: &[u8]) -> Vec<u8> {
        let dir = std::env::temp_dir().join(format!("nova-auv3-parity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (input_file, output_file) = (dir.join(format!("{n}.in")), dir.join(format!("{n}.out")));
        std::fs::write(&input_file, input).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env(
                TASK_ENV,
                format!(
                    "{task}\n{}\n{}\n{}",
                    spec.display(),
                    input_file.display(),
                    output_file.display()
                ),
            )
            .status()
            .unwrap();
        assert!(
            status.success(),
            "the {task} child failed for {}",
            spec.display()
        );
        let output = std::fs::read(&output_file).unwrap();
        let _ = std::fs::remove_file(&input_file);
        let _ = std::fs::remove_file(&output_file);
        output
    }

    /// The child's side: one task on one build, on the main thread.
    fn child(task: &str) {
        let mut lines = task.lines();
        let (kind, spec, input, output) = (
            lines.next().unwrap(),
            PathBuf::from(lines.next().unwrap()),
            PathBuf::from(lines.next().unwrap()),
            PathBuf::from(lines.next().unwrap()),
        );
        let input = std::fs::read(input).unwrap();
        let result: Vec<u8> = match kind {
            "presets" => format!("{:?}", open(&spec).factory_presets()).into_bytes(),
            "save" => save_edited(&spec),
            "load-values" => load_values(&spec, &input).into_bytes(),
            "render" => render(&spec, 64)
                .iter()
                .flat_map(|channel| {
                    channel
                        .iter()
                        .flat_map(|sample| sample.to_bits().to_le_bytes())
                })
                .collect(),
            other => panic!("unknown task {other}"),
        };
        std::fs::write(output, result).unwrap();
    }
}
