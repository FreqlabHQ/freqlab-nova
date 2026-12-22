//! The task graph that builds a package's bundles: the editor, the plugin crate, the CLAP,
//! the clap-wrapper and native formats, and the helper a plugin that hosts plugins carries.

use std::collections::HashMap;

use nova_build_ops::targets::{PluginTarget, Target};
use nova_build_ops::{BuildContext, InstallScope, package_task_id};
use nova_workflow::TaskNode;

use super::{TargetId, TaskKind, TaskPlan};

pub(super) struct ArtifactPlan {
    pub(super) graph: TaskPlan,
    pub(super) build_by_target: HashMap<Target, TaskNode>,
}

#[expect(
    clippy::expect_used,
    reason = "each follows from the targets: CLAP and the wrapper formats plan the default \
              Rust build, the standalone wrapper its own, and both plan the GUI build first"
)]
pub(super) fn build_artifact_plan(
    ctx: &BuildContext,
    targets: &[Target],
    clean_first: bool,
    standalone_plugin_id: Option<String>,
    install_checks: Option<(&[PluginTarget], InstallScope)>,
) -> ArtifactPlan {
    let mut graph = TaskPlan::new();
    let mut build_by_target = HashMap::new();
    let clean = clean_first.then(|| graph.task(package_task_id(ctx, "clean"), TaskKind::Clean));
    let checks = install_checks
        .map(|(targets, scope)| {
            targets
                .iter()
                .map(|target| {
                    let check = graph.task(
                        package_task_id(ctx, &format!("check-install-scope-{}", target.id())),
                        TaskKind::CheckInstallScope {
                            target: *target,
                            scope,
                        },
                    );
                    (target.target(), check)
                })
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    let native_vst3 =
        targets.contains(&Target::Vst3) && ctx.vst3_backend() == nova_manifest::Backend::Native;
    let native_au =
        targets.contains(&Target::Au) && ctx.au_backend() == nova_manifest::Backend::Native;
    let native_aax =
        targets.contains(&Target::Aax) && ctx.aax_backend() == nova_manifest::Backend::Native;
    // The CLAP build, which the clap-wrapper formats link too; a native VST3, AU or AAX is
    // a build of its own.
    let needs_default = targets.iter().any(|target| match target {
        Target::Clap => true,
        Target::Vst3 => !native_vst3,
        Target::Au => !native_au,
        Target::Aax => !native_aax,
        _ => false,
    });
    let native_standalone = targets.contains(&Target::Standalone)
        && ctx.standalone_backend() == nova_manifest::Backend::Native;
    let needs_standalone = targets.contains(&Target::Standalone) && !native_standalone;
    let build_gui = if needs_default
        || targets.contains(&Target::Standalone)
        || targets.contains(&Target::Auv3)
        || native_vst3
        || native_au
        || native_aax
    {
        let build_gui = graph.task(package_task_id(ctx, "build-gui"), TaskKind::BuildGui);
        if let Some(clean) = clean {
            graph.depends_on(build_gui, clean);
        }
        // Linux: the plugin embeds the editor helper, so it is built first; every Rust
        // build waits for the GUI, and the GUI for it.
        if ctx.needs_editor_helper() {
            let helper = graph.task(
                package_task_id(ctx, "build-editor-helper"),
                TaskKind::BuildEditorHelper,
            );
            if let Some(clean) = clean {
                graph.depends_on(helper, clean);
            }
            graph.depends_on(build_gui, helper);
        }
        Some(build_gui)
    } else {
        None
    };
    let rust_default = if needs_default {
        let rust = graph.task(
            package_task_id(ctx, "build-rust-default"),
            TaskKind::BuildRustDefault,
        );
        graph.depends_on(rust, build_gui.expect("default Rust build needs GUI"));
        Some(rust)
    } else {
        None
    };
    let rust_standalone = if needs_standalone {
        let rust = graph.task(
            package_task_id(ctx, "build-rust-standalone"),
            TaskKind::BuildRustStandalone,
        );
        graph.depends_on(rust, build_gui.expect("standalone Rust build needs GUI"));
        Some(rust)
    } else {
        None
    };
    if targets.contains(&Target::Clap) {
        let clap = graph.task(package_task_id(ctx, "package-clap"), TaskKind::PackageClap);
        graph.depends_on(
            clap,
            rust_default.expect("CLAP packaging needs default Rust build"),
        );
        if let Some(check) = checks.get(&Target::Clap) {
            graph.depends_on(clap, *check);
        }
        build_by_target.insert(Target::Clap, clap);
    }
    let needs_vst3 = targets.contains(&Target::Vst3) && !native_vst3;
    let needs_au = targets.contains(&Target::Au) && !native_au;
    if needs_vst3 || needs_au {
        let configure = graph.task(
            package_task_id(ctx, "configure-wrapper-plugins"),
            TaskKind::ConfigureWrapperPlugins {
                vst3: needs_vst3 || (!native_vst3 && ctx.platform.supports_vst3()),
                au: needs_au || (!native_au && ctx.platform.supports_au()),
            },
        );
        graph.depends_on(
            configure,
            rust_default.expect("wrapper builds need default Rust build"),
        );
        for target in [Target::Vst3, Target::Au] {
            if let Some(check) = checks.get(&target) {
                graph.depends_on(configure, *check);
            }
        }
        if needs_vst3 {
            let vst3 = graph.task(
                package_task_id(ctx, "build-vst3"),
                TaskKind::BuildVst3Bundle,
            );
            graph.depends_on(vst3, configure);
            build_by_target.insert(Target::Vst3, vst3);
        }
        if needs_au {
            let au = graph.task(package_task_id(ctx, "build-au"), TaskKind::BuildAuBundle);
            graph.depends_on(au, configure);
            build_by_target.insert(Target::Au, au);
        }
    }
    if targets.contains(&Target::Aax) && !native_aax {
        let configure = graph.task(
            package_task_id(ctx, "configure-wrapper-aax"),
            TaskKind::ConfigureWrapperAax,
        );
        graph.depends_on(
            configure,
            rust_default.expect("AAX wrapper needs default Rust build"),
        );
        if let Some(check) = checks.get(&Target::Aax) {
            graph.depends_on(configure, *check);
        }
        let aax = graph.task(package_task_id(ctx, "build-aax"), TaskKind::BuildAaxBundle);
        graph.depends_on(aax, configure);
        build_by_target.insert(Target::Aax, aax);
    }
    if needs_standalone {
        let configure = graph.task(
            package_task_id(ctx, "configure-wrapper-standalone"),
            TaskKind::ConfigureWrapperStandalone,
        );
        graph.depends_on(
            configure,
            rust_standalone.expect("standalone wrapper needs Rust build"),
        );
        let standalone = graph.task(
            package_task_id(ctx, "build-standalone"),
            TaskKind::BuildStandaloneBundle {
                plugin_id: standalone_plugin_id.clone(),
            },
        );
        graph.depends_on(standalone, configure);
        build_by_target.insert(Target::Standalone, standalone);
    }
    if native_standalone {
        let standalone = graph.task(
            package_task_id(ctx, "build-standalone-native"),
            TaskKind::BuildStandaloneNative {
                plugin_id: standalone_plugin_id,
            },
        );
        if let Some(build_gui) = build_gui {
            graph.depends_on(standalone, build_gui);
        }
        // One cargo build at a time over the plugin crate: after the others.
        for (_, task) in build_by_target.iter() {
            graph.depends_on(standalone, *task);
        }
        if let Some(rust) = rust_default {
            graph.depends_on(standalone, rust);
        }
        build_by_target.insert(Target::Standalone, standalone);
    }
    if native_vst3 {
        let vst3 = graph.task(
            package_task_id(ctx, "build-vst3-native"),
            TaskKind::BuildVst3Native,
        );
        if let Some(build_gui) = build_gui {
            graph.depends_on(vst3, build_gui);
        }
        if let Some(check) = checks.get(&Target::Vst3) {
            graph.depends_on(vst3, *check);
        }
        // The VST3 build replaces the library in cargo's output directory, which the CLAP
        // packaging and the wrapper builds read: it goes after them.
        for (_, task) in build_by_target.iter() {
            graph.depends_on(vst3, *task);
        }
        if let Some(rust) = rust_default {
            graph.depends_on(vst3, rust);
        }
        build_by_target.insert(Target::Vst3, vst3);
    }
    if native_au {
        let au = graph.task(
            package_task_id(ctx, "build-au-native"),
            TaskKind::BuildAuNative,
        );
        if let Some(build_gui) = build_gui {
            graph.depends_on(au, build_gui);
        }
        if let Some(check) = checks.get(&Target::Au) {
            graph.depends_on(au, *check);
        }
        // Like the native VST3's, the AU build replaces the library in cargo's output
        // directory: it goes after every other build that reads it.
        for (_, task) in build_by_target.iter() {
            graph.depends_on(au, *task);
        }
        if let Some(rust) = rust_default {
            graph.depends_on(au, rust);
        }
        build_by_target.insert(Target::Au, au);
    }
    if native_aax {
        let aax = graph.task(
            package_task_id(ctx, "build-aax-native"),
            TaskKind::BuildAaxNative,
        );
        if let Some(build_gui) = build_gui {
            graph.depends_on(aax, build_gui);
        }
        if let Some(check) = checks.get(&Target::Aax) {
            graph.depends_on(aax, *check);
        }
        // Its build replaces the library in cargo's output directory too: after the others.
        for (_, task) in build_by_target.iter() {
            graph.depends_on(aax, *task);
        }
        if let Some(rust) = rust_default {
            graph.depends_on(aax, rust);
        }
        build_by_target.insert(Target::Aax, aax);
    }
    if targets.contains(&Target::Auv3) {
        let auv3 = graph.task(
            package_task_id(ctx, "build-auv3-native"),
            TaskKind::BuildAuv3Native,
        );
        if let Some(build_gui) = build_gui {
            graph.depends_on(auv3, build_gui);
        }
        // Its two cargo builds (the container's and the extension's) write the program
        // path the standalone build writes: after every other build.
        for (_, task) in build_by_target.iter() {
            graph.depends_on(auv3, *task);
        }
        if let Some(rust) = rust_default {
            graph.depends_on(auv3, rust);
        }
        build_by_target.insert(Target::Auv3, auv3);
    }
    // A plugin that hosts plugins carries the helper that scans and runs them in each
    // bundle, put there before the bundle is signed.
    if ctx.hosts_plugins() && !build_by_target.is_empty() {
        let helper = graph.task(
            package_task_id(ctx, "build-host-helper"),
            TaskKind::BuildHostHelper,
        );
        if let Some(clean) = clean {
            graph.depends_on(helper, clean);
        }
        for task in build_by_target.values() {
            graph.depends_on(*task, helper);
        }
    }
    ArtifactPlan {
        graph,
        build_by_target,
    }
}
