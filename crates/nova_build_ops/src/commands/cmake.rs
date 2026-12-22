//! Building one target of a configured CMake tree.

use std::path::Path;
use std::process::Command;

use crate::Result;
use crate::context::BuildContext;
use crate::process::{Run, run};
use crate::targets::Platform;

/// Warnings the vendored SDKs (AudioUnitSDK, the VST3 SDK) raise under Xcode, switched
/// off so a plugin's build log isn't about code its author doesn't own.
const XCODE_SDK_WARNING_FLAGS: &str = "OTHER_CPLUSPLUSFLAGS=$(inherited) -Wno-unknown-warning-option -Wno-gnu-statement-expression-from-macro-expansion -Wno-shorten-64-to-32 -Wno-perf-constraint-implies-noexcept";

/// `cmake --build <build_dir> --target <target> --config <config>`. One named target
/// rather than everything, so each task builds, and fails, on its own.
pub(crate) fn build_target(
    ctx: &BuildContext,
    build_dir: &Path,
    target: &str,
    config: &str,
) -> Result<()> {
    let mut build = Command::new("cmake");
    build
        .arg("--build")
        .arg(build_dir)
        .args(["--target", target, "--config", config])
        .current_dir(&ctx.root);
    if ctx.platform == Platform::Macos {
        build.args(["--", "-quiet", XCODE_SDK_WARNING_FLAGS]);
        Run::new(&mut build).formatted_by("xcbeautify")?;
    } else {
        run(&mut build)?;
    }
    Ok(())
}

/// A CMake boolean option's value.
pub(crate) fn on_off(value: bool) -> &'static str {
    if value { "ON" } else { "OFF" }
}
