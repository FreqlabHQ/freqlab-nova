//! The AAX Validator (Avid's DSH test runner): the selected tests run on a staged copy
//! of the bundle, and each must leave a passing result.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::Value;

use super::AaxValidatorConfig;
use super::tools::ensure_aax_validator_dtt;
use crate::Result;
use crate::console::{print_detail, print_section};
use crate::context::BuildContext;
use crate::paths::remove_inside;
use crate::paths::{copy_path, ensure_exists};
use crate::process::{CommandError, Run};
use crate::profile::BuildProfile;

pub(super) fn validate_aax(
    ctx: &BuildContext,
    profile: BuildProfile,
    config: &AaxValidatorConfig,
) -> Result<()> {
    let aax = ctx.aax_bundle(profile);
    ensure_exists(&aax, "AAX artifact")?;
    crate::commands::report::timed(ctx, "aax-validator", "aax", serde_json::json!({}), || {
        run_aax_validator(ctx, &aax, config)
    })
}

fn run_aax_validator(ctx: &BuildContext, aax: &Path, config: &AaxValidatorConfig) -> Result<()> {
    let results_dir = ctx.nova_dir().join("validation").join("aax");
    // A fresh directory prevents a previous pass result from masking a missing
    // validator output if DTT exits early or changes a result reference.
    remove_inside(&ctx.nova_dir(), &results_dir)?;
    fs::create_dir_all(&results_dir)?;
    let aax = stage_aax_for_validator(&results_dir, aax)?;

    print_section("AAX validator");
    println!("  Target: {}", aax.display());
    println!("  Selected tests: {}", config.required_tests.len());
    for skipped in &config.skipped_tests {
        print_detail(&format!("Skipping {}: {}.", skipped.id, skipped.reason));
    }

    run_aax_validator_dtt(ctx, &aax, &results_dir, config)?;

    assert_aax_validator_results(&results_dir, &config.required_tests)
}

fn run_aax_validator_dtt(
    ctx: &BuildContext,
    aax: &Path,
    results_dir: &Path,
    config: &AaxValidatorConfig,
) -> Result<()> {
    let dtt = ensure_aax_validator_dtt(ctx)?;
    let aax_search_dir = aax
        .parent()
        .ok_or_else(|| format!("AAX bundle path has no parent directory: {}", aax.display()))?;
    println!("  $ {}", dtt.display());

    for (index, test_id) in config.required_tests.iter().enumerate() {
        let test_dir =
            results_dir
                .join("dtt")
                .join(format!("{:02}-{}", index + 1, test_id.replace('.', "_")));
        let log_dir = test_dir.join("logs");
        fs::create_dir_all(&test_dir)?;
        fs::create_dir_all(&log_dir)?;

        // DTT is Avid's scripting layer for DigiShell. The bundled ValidatorRunAllTests
        // script is used rather than DigiShell's stdin, which hosted Windows CI can drop.
        // The script expects a directory for `findaaxplugins` to search; the bundle path
        // itself gives a different result shape on some packages.
        let mut command = Command::new(&dtt);
        command
            .arg("--script")
            .arg("ValidatorRunAllTests")
            .arg("--no_pref_delete")
            .arg("--no_move_options")
            .arg("--disable_digitrace")
            .arg("--verbose")
            .arg("--logdir")
            .arg(&log_dir)
            .arg("--arg")
            .arg(format!("pi_path={}", aax_search_dir.display()))
            .arg("--arg")
            .arg(format!("out_path={}", test_dir.display()))
            .arg("--arg")
            .arg("result_format=json")
            .arg("--arg")
            .arg(format!("test_id={test_id}"))
            .current_dir(dtt.parent().unwrap_or(&ctx.root));
        let output = run_aax_validator_process(
            &mut command,
            aax_validator_timeout(ctx, config.timeout_secs)?,
        )?;
        let stdout_path = test_dir.join("dtt-stdout.log");
        let stderr_path = test_dir.join("dtt-stderr.log");
        fs::write(&stdout_path, &output.stdout)?;
        fs::write(&stderr_path, &output.stderr)?;

        let result_path = aax_validator_result_path(results_dir, index, test_id);
        let dtt_result = find_aax_validator_dtt_result(&test_dir, test_id)?;
        // DTT writes result files with connection-specific suffixes. Copy each one to
        // a deterministic per-test path so CI artifacts and final pass/fail checks do
        // not depend on DigiShell connection IDs.
        fs::copy(&dtt_result, &result_path).map_err(|err| {
            format!(
                "failed to copy AAX validator result {} to {}: {err}",
                dtt_result.display(),
                result_path.display()
            )
        })?;

        if !output.status.success() {
            print_aax_validator_output(&output.stdout, &output.stderr);
            print_aax_validator_result(&result_path)?;
            print_aax_validator_dtt_logs(&log_dir)?;
            return Err(format!(
                "AAX validator/DTT failed while running {test_id}; see {} and {}",
                stdout_path.display(),
                result_path.display()
            )
            .into());
        }
    }

    Ok(())
}

fn find_aax_validator_dtt_result(test_dir: &Path, test_id: &str) -> Result<PathBuf> {
    let result_dir = test_dir.join("run_all_tests_result");
    let expected_prefix = format!("{test_id}__");
    let mut matches = Vec::new();
    for entry in fs::read_dir(&result_dir).map_err(|err| {
        format!(
            "failed to read AAX validator DTT result directory {}: {err}",
            result_dir.display()
        )
    })? {
        let path = entry?.path();
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if file_name.starts_with(&expected_prefix)
            && path.extension().is_some_and(|ext| ext == "json")
        {
            matches.push(path);
        }
    }
    match matches.as_slice() {
        [path] => Ok(path.clone()),
        [] => Err(format!(
            "AAX validator/DTT did not write a JSON result for {test_id} under {}",
            result_dir.display()
        )
        .into()),
        _ => Err(format!(
            "AAX validator/DTT wrote multiple JSON results for {test_id} under {}",
            result_dir.display()
        )
        .into()),
    }
}

fn assert_aax_validator_results(results_dir: &Path, required_tests: &[String]) -> Result<()> {
    let mut failed = Vec::new();
    for (index, test_id) in required_tests.iter().enumerate() {
        let result_path = aax_validator_result_path(results_dir, index, test_id);
        // DTT's exit status isn't enough: the JSON result records the test ID and its
        // `result_status`, which CI logs and artifacts are checked against.
        let status = aax_validator_result_status(&result_path)?;
        if status == "E_COMPLETED_PASS" {
            print_detail(&format!("AAX validator PASS: {test_id}"));
        } else {
            print_detail(&format!(
                "AAX validator FAIL: {test_id} ({status}); see {}",
                result_path.display()
            ));
            failed.push(format!("{test_id} ({status})"));
        }
    }
    if !failed.is_empty() {
        return Err(format!(
            "AAX validator reported failed validation results: {}",
            failed.join(", ")
        )
        .into());
    }
    Ok(())
}

/// Runs DTT with its output captured. A run past `timeout` is stopped and what it had
/// printed is shown: usually the only clue when the validator hangs loading a bundle.
fn run_aax_validator_process(command: &mut Command, timeout: Duration) -> Result<Output> {
    match Run::new(command).quiet().output_within(timeout) {
        Ok(output) => Ok(output),
        Err(CommandError::TimedOut { after, output, .. }) => {
            print_aax_validator_output(&output.stdout, &output.stderr);
            Err(format!(
                "AAX validator process timed out after {} seconds",
                after.as_secs()
            )
            .into())
        }
        Err(error) => Err(error.into()),
    }
}

fn aax_validator_timeout(ctx: &BuildContext, default_seconds: u64) -> Result<Duration> {
    let seconds = match ctx.settings.get("AAX_VALIDATOR_TIMEOUT_SECS") {
        Some(value) => {
            let value = value.to_string_lossy();
            value.parse::<u64>().map_err(|err| {
                format!("failed to parse AAX_VALIDATOR_TIMEOUT_SECS={value}: {err}")
            })?
        }
        None => default_seconds,
    };
    Ok(Duration::from_secs(seconds))
}

fn stage_aax_for_validator(results_dir: &Path, aax: &Path) -> Result<PathBuf> {
    let bundle_name = aax
        .file_name()
        .ok_or_else(|| format!("AAX bundle path has no file name: {}", aax.display()))?;
    let staged_aax = results_dir.join("input").join(bundle_name);
    // DSH/DTT handle a search directory without spaces more reliably, but the bundle keeps
    // its name: DTT's discovery inspects bundle structure, and a renamed bundle can make
    // `findaaxplugins` miss a valid plug-in.
    remove_inside(results_dir, &staged_aax)?;
    if let Some(parent) = staged_aax.parent() {
        fs::create_dir_all(parent)?;
    }
    copy_path(aax, &staged_aax)?;
    Ok(staged_aax)
}

fn print_aax_validator_output(stdout: &[u8], stderr: &[u8]) {
    let stdout = String::from_utf8_lossy(stdout);
    if !stdout.trim().is_empty() {
        println!("========== AAX validator stdout ==========");
        println!("{stdout}");
    }
    let stderr = String::from_utf8_lossy(stderr);
    if !stderr.trim().is_empty() {
        println!("========== AAX validator stderr ==========");
        println!("{stderr}");
    }
}

fn print_aax_validator_result(path: &Path) -> Result<()> {
    let content = fs::read_to_string(path).map_err(|err| {
        format!(
            "failed to read AAX validator result {}: {err}",
            path.display()
        )
    })?;
    println!(
        "========== AAX validator result ({}) ==========",
        path.display()
    );
    println!("{content}");
    Ok(())
}

fn print_aax_validator_dtt_logs(log_dir: &Path) -> Result<()> {
    for path in collect_files(log_dir)? {
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !file_name.ends_with(".txt") {
            continue;
        }
        let content = fs::read_to_string(&path).map_err(|err| {
            format!(
                "failed to read AAX validator DTT log {}: {err}",
                path.display()
            )
        })?;
        println!(
            "========== AAX validator DTT log ({}) ==========",
            path.display()
        );
        let max_len = 64 * 1024;
        if content.len() > max_len {
            let split = content
                .char_indices()
                .map(|(index, _)| index)
                .take_while(|index| *index <= max_len)
                .last()
                .unwrap_or(0);
            println!("{}", &content[..split]);
            println!(
                "... truncated {} bytes from {}",
                content.len() - split,
                path.display()
            );
        } else {
            println!("{content}");
        }
    }
    Ok(())
}

fn collect_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    if !root.exists() {
        return Ok(files);
    }
    collect_files_inner(root, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_files_inner(path: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files_inner(&path, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}

fn aax_validator_result_path(results_dir: &Path, index: usize, test_id: &str) -> PathBuf {
    results_dir.join(format!(
        "{:02}-{}.json",
        index + 1,
        test_id.replace('.', "_")
    ))
}

fn aax_validator_result_status(path: &Path) -> Result<String> {
    let content = fs::read_to_string(path).map_err(|err| {
        format!(
            "failed to read AAX validator result {}: {err}",
            path.display()
        )
    })?;
    let json: Value = serde_json::from_str(&content).map_err(|err| {
        format!(
            "failed to parse AAX validator result {}: {err}",
            path.display()
        )
    })?;
    json.get("result_status")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            format!(
                "AAX validator result did not include result_status: {}",
                path.display()
            )
            .into()
        })
}
