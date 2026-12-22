//! The editor build (`src-gui`): pnpm in a Nova workspace, npm in a standalone project.

use std::fs;
use std::path::Path;
use std::process::Command;

use nova_workflow::TaskOutcome;
use serde_json::Value;

use super::codegen::run_codegen;
use super::tools::command_for_platform;
use crate::Result;
use crate::context::BuildContext;
use crate::process::run;

pub(crate) fn build_gui(ctx: &BuildContext) -> Result<TaskOutcome> {
    run_codegen(ctx)?;
    let package_json = ctx.gui_dir().join("package.json");
    if !package_json.exists() {
        return Ok(TaskOutcome::skipped("src-gui/package.json was not found"));
    }
    if !has_package_script(&package_json, "build")? {
        return Ok(TaskOutcome::skipped(format!(
            "no build script was found in {}",
            package_json.display()
        )));
    }
    let package = read_package_json(&package_json)?;
    if !is_pnpm_workspace(ctx) {
        let gui = ctx.gui_dir();
        if !install_is_current(
            &gui.join("node_modules/.package-lock.json"),
            &[package_json, gui.join("package-lock.json")],
        ) {
            run(Command::new(command_for_platform(ctx.platform, "npm")?)
                .arg("install")
                .current_dir(&gui))?;
        }
        run(Command::new(command_for_platform(ctx.platform, "npm")?)
            .args(["run", "build"])
            .current_dir(ctx.gui_dir()))?;
        return Ok(TaskOutcome::Completed);
    }

    let package_name = package_name(&package, &package_json)?;
    if !install_is_current(
        &ctx.root.join("node_modules/.modules.yaml"),
        &[
            package_json,
            ctx.root.join("package.json"),
            ctx.root.join("pnpm-workspace.yaml"),
            ctx.root.join("pnpm-lock.yaml"),
        ],
    ) {
        run(Command::new(command_for_platform(ctx.platform, "pnpm")?)
            .arg("install")
            .current_dir(&ctx.root))?;
    }
    // `<name>...` selects the package and its workspace dependencies, transitive ones
    // included, which need their dist before the GUI typechecks; pnpm runs them in
    // dependency order.
    let selector = format!("{package_name}...");
    run(Command::new(command_for_platform(ctx.platform, "pnpm")?)
        .args(["--filter", &selector, "run", "--if-present", "build"])
        .current_dir(&ctx.root))?;
    Ok(TaskOutcome::Completed)
}

/// Whether the packages are installed for what `inputs` ask: `stamp`, which the package
/// manager rewrites on every install, exists and none of `inputs` (the package and lock
/// files that exist) changed after it. A build then skips the install, which otherwise
/// takes seconds even when it has nothing to do.
fn install_is_current(stamp: &Path, inputs: &[std::path::PathBuf]) -> bool {
    let modified = |path: &Path| fs::metadata(path).and_then(|meta| meta.modified()).ok();
    let Some(installed) = modified(stamp) else {
        return false;
    };
    inputs
        .iter()
        .filter_map(|input| modified(input))
        .all(|changed| changed <= installed)
}

fn is_pnpm_workspace(ctx: &BuildContext) -> bool {
    ctx.root.join("package.json").exists() && ctx.root.join("pnpm-workspace.yaml").exists()
}

fn has_package_script(package_json: &Path, script: &str) -> Result<bool> {
    let json = read_package_json(package_json)?;
    Ok(json
        .get("scripts")
        .and_then(Value::as_object)
        .and_then(|scripts| scripts.get(script))
        .and_then(Value::as_str)
        .is_some())
}

fn read_package_json(package_json: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(package_json)?)?)
}

fn package_name(json: &Value, package_json: &Path) -> Result<String> {
    json.get("name")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("package name not found in {}", package_json.display()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_install_is_skipped_only_while_nothing_it_reads_has_changed() {
        let dir = std::env::temp_dir().join(format!("nova-gui-install-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("node_modules")).unwrap();
        let package = dir.join("package.json");
        let lock = dir.join("pnpm-lock.yaml");
        let stamp = dir.join("node_modules/.modules.yaml");
        let inputs = [package.clone(), lock.clone(), dir.join("absent.yaml")];
        fs::write(&package, "{}").unwrap();
        fs::write(&lock, "").unwrap();
        assert!(!install_is_current(&stamp, &inputs), "never installed");

        let at = |seconds| std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let touch = |path: &Path, seconds| {
            fs::File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
                .unwrap()
                .set_modified(at(seconds))
                .unwrap();
        };
        touch(&package, 1_000);
        touch(&lock, 1_000);
        touch(&stamp, 2_000);
        assert!(install_is_current(&stamp, &inputs));
        touch(&lock, 3_000);
        assert!(!install_is_current(&stamp, &inputs), "the lockfile changed");
        fs::remove_dir_all(&dir).unwrap();
    }
}
