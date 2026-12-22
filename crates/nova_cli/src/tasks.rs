//! The build task planner and executor behind both `cargo xtask` (this repository) and
//! `nova` (any Nova project).
//!
//! The project root is a parameter, so `nova` can build a project outside this
//! repository while clap-wrapper still comes from the Nova checkout.
//!
//! The doc comment on each `*Args` struct is its command's `--help` summary in `nova`;
//! `cargo xtask` takes it from the doc comment on its [`Command`] variant, which repeats
//! it word for word. The structs flattened into them ([`BackendArgs`], [`PackageArg`],
//! [`PackagesArgs`]) set `about = None`: clap would otherwise take their doc comment for
//! the summary of a command that flattens them and has none of its own. The private
//! `PlanArgs` carries a plain comment instead.

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Args, Subcommand, ValueEnum};
use nova_build_ops::{
    BuildConfig, BuildContext, BuildProfile, ExternalValidatorConfig, InstallScope,
    RustPluginBuild, UninstallScope, Uninstalled, WrapperBuild, WrapperTarget, build_editor_helper,
    build_gui, build_host_helper, build_native_aax, build_native_au, build_native_auv3,
    build_native_standalone, build_native_vst3, build_rust_plugin, build_wrapper_target,
    check_install_dir, clean, configure_wrapper, install_plugin_target, launch, package_clap,
    package_task_id, print_build_outputs, resolve_build_targets_from_metadata,
    resolve_plugin_targets_from_metadata, resolve_validate_targets_from_metadata, select_packages,
    select_single_package,
    targets::{Auv3Platform, PluginTarget, Target, ValidateTarget},
    uninstall_plugin_target, validate_plugin_target,
};
use nova_workflow::{FailurePolicy, TaskGraph, TaskOutcome, execute_plan, failure_policy};

/// The result of a build task: its error says what failed and is typed with
/// `nova_build_ops`'s error kinds.
pub type Result<T> = nova_build_ops::Result<T>;

mod backends;
mod plan;
mod validators;
pub use backends::BackendArgs;
use plan::build_artifact_plan;
use validators::external_validator_config;
type TaskPlan = TaskGraph<TaskKind>;

/// Paths for a run: the plugin workspace and the clap-wrapper build directory. Prints a
/// note to stderr for each `.env` key that is only read from the environment.
///
/// # Errors
///
/// `<root>/.env` exists but can't be read or doesn't parse.
pub fn config(root: PathBuf, wrapper_dir: PathBuf) -> Result<BuildConfig> {
    let config = BuildConfig::load(root, wrapper_dir, "nova-plugins")?;
    for key in config.settings.ignored_keys() {
        eprintln!("note: {key} in .env is not used; set it in the environment");
    }
    Ok(config)
}

/// Runs one build task command (`nova <command>` or `cargo xtask <command>`).
///
/// # Errors
///
/// - No package can be selected: `-p` names none in the workspace, none is named and
///   the workspace has several, or `cargo metadata` fails.
/// - plugin.toml is invalid, or the arguments don't fit it (`--platform ios` without
///   `-t auv3`).
/// - A task fails (a build, install, uninstall, validator, launch or clean step); with
///   `--continue-on-error` the package's other targets run first.
pub fn run(config: &BuildConfig, command: Command) -> Result<()> {
    match command {
        Command::Build(args) => execute_build(config, args),
        Command::Install(args) => execute_install(config, args),
        Command::Uninstall(args) => execute_uninstall(config, args),
        Command::Validate(args) => validate(config, args).outcome,
        Command::Launch(args) => execute_launch(config, args),
        Command::Clean(args) => execute_clean(config, args),
        Command::Codegen(args) => execute_codegen(config, args),
    }
}

/// The build tasks `nova` and `cargo xtask` share. Each command's summary is the doc
/// comment of its arguments.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Build plugin bundles (debug unless --release).
    Build(BuildArgs),
    /// Build, then install the bundles where DAWs find them.
    Install(InstallArgs),
    /// Remove installed bundles from where DAWs find them.
    Uninstall(UninstallArgs),
    /// Build, then run the format validators: clap-validator, the VST3 validator, auval,
    /// pluginval and the AAX validator.
    Validate(ValidateArgs),
    /// Build the standalone app and run it.
    Launch(LaunchArgs),
    /// Remove Nova's build outputs from the Cargo target folder.
    Clean(CleanArgs),
    /// Regenerate params.lock and src-gui/src/nova.generated.ts from plugin.toml.
    Codegen(CodegenArgs),
}

/// `-p` on the commands that act on one plugin package.
#[derive(Debug, Clone, Default, Args)]
#[command(about = None, long_about = None)]
pub struct PackageArg {
    /// The plugin package (default: the workspace's only one).
    #[arg(short = 'p', long = "package")]
    package: Option<String>,
}

impl PackageArg {
    /// The package `-p` named; `None` for the workspace's only one.
    pub fn name(&self) -> Option<&str> {
        self.package.as_deref()
    }
}

/// `-p` or `--all` on the commands that can act on several plugin packages.
#[derive(Debug, Clone, Default, Args)]
#[command(about = None, long_about = None)]
pub struct PackagesArgs {
    /// The plugin package (default: the workspace's only one).
    #[arg(short = 'p', long = "package", conflicts_with = "all")]
    package: Option<String>,
    /// Every plugin package in the workspace.
    #[arg(short = 'a', long)]
    all: bool,
}

impl PackagesArgs {
    fn one(package: &str) -> Self {
        Self {
            package: Some(package.to_string()),
            all: false,
        }
    }

    fn select(&self, config: &BuildConfig) -> Result<Vec<String>> {
        select_packages(config, self.package.as_deref(), self.all)
    }
}

// How a plan of several tasks runs.
#[derive(Debug, Clone, Copy, Default, Args)]
struct PlanArgs {
    /// Print the tasks that would run without running them.
    #[arg(long)]
    dry_run: bool,
    /// Keep going with the other targets when one fails.
    #[arg(long)]
    continue_on_error: bool,
}

/// Build plugin bundles (debug unless --release).
#[derive(Debug, Clone, Args)]
pub struct BuildArgs {
    #[command(flatten)]
    packages: PackagesArgs,
    /// Optimized build with the editor embedded (debug builds load it from `nova dev`).
    #[arg(long)]
    release: bool,
    /// Remove previous build outputs first.
    #[arg(long)]
    clean: bool,
    #[command(flatten)]
    plan: PlanArgs,
    /// Formats to build, comma-separated (default: every format in plugin.toml and the
    /// standalone app; `clap` needs no CMake).
    #[arg(short = 't', long, value_enum, value_delimiter = ',', num_args = 1..)]
    target: Vec<Target>,
    /// Build the standalone app of this plugin only (packages with several plugins).
    #[arg(long = "plugin-id")]
    plugin_id: Option<String>,
    /// Cargo features to enable for the plugin crate, comma-separated.
    #[arg(long, value_delimiter = ',')]
    features: Vec<String>,
    /// Release builds: keep symbols for crash reports beside each bundle (`.dSYM` on
    /// macOS, `.debug` on Linux, the PDB on Windows). The bundles are stripped either way.
    #[arg(long)]
    symbols: bool,
    /// The platform `-t auv3` builds for: `macos` (the default), `ios` (a device; installing
    /// needs a provisioning profile) or `ios-simulator`.
    #[arg(long, value_enum)]
    platform: Option<Auv3Platform>,
    #[command(flatten)]
    backend: BackendArgs,
}

/// Build, then install the bundles where DAWs find them.
#[derive(Debug, Clone, Args)]
pub struct InstallArgs {
    #[command(flatten)]
    packages: PackagesArgs,
    /// Install the release build (default: the debug build).
    #[arg(long)]
    release: bool,
    /// Where to install: `user` (your own plug-in folders), `system` (the machine's; may
    /// need administrator rights) or `default` (`user`, except AAX, which only has
    /// `system`).
    #[arg(short = 's', long, value_enum, default_value_t = InstallScopeArg::Default)]
    scope: InstallScopeArg,
    #[command(flatten)]
    plan: PlanArgs,
    /// Formats to install, comma-separated (default: every format in plugin.toml).
    #[arg(short = 't', long, value_enum, value_delimiter = ',', num_args = 1..)]
    target: Vec<PluginTarget>,
    #[command(flatten)]
    backend: BackendArgs,
}

/// Remove installed bundles from where DAWs find them.
#[derive(Debug, Clone, Args)]
pub struct UninstallArgs {
    #[command(flatten)]
    packages: PackagesArgs,
    /// Which install to remove: `user`, `system`, or `all` for both.
    #[arg(short = 's', long, value_enum, default_value_t = UninstallScopeArg::All)]
    scope: UninstallScopeArg,
    /// Formats to uninstall, comma-separated (default: every format in plugin.toml).
    #[arg(short = 't', long, value_enum, value_delimiter = ',', num_args = 1..)]
    target: Vec<PluginTarget>,
    /// List what would be removed without removing it.
    #[arg(long)]
    dry_run: bool,
    /// Keep going with the other targets when one fails.
    #[arg(long)]
    continue_on_error: bool,
}

/// Build, then run the format validators: clap-validator, the VST3 validator, auval,
/// pluginval and the AAX validator.
#[derive(Debug, Clone, Args)]
pub struct ValidateArgs {
    #[command(flatten)]
    packages: PackagesArgs,
    /// Validate the release build (default: the debug build).
    #[arg(long)]
    release: bool,
    #[command(flatten)]
    plan: PlanArgs,
    /// Checks to run, comma-separated (default: both). `build-artifacts` only builds the
    /// bundles; `external-validators` builds them and runs the validators.
    #[arg(long, value_enum, value_delimiter = ',', num_args = 1..)]
    checks: Vec<ValidateCheckArg>,
    /// Formats to validate, comma-separated (default: every format in plugin.toml).
    #[arg(short = 't', long, value_enum, value_delimiter = ',', num_args = 1..)]
    target: Vec<ValidateTarget>,
    /// pluginval strictness levels to run on VST3 and AU, each separately (5 is
    /// pluginval's standard; 10 adds stress and extreme tests).
    #[arg(long, value_delimiter = ',', num_args = 1.., default_values_t = vec![5u8, 10u8])]
    pluginval_strictness: Vec<u8>,
    /// pluginval real-time safety checks inside process (macOS and Linux).
    #[arg(long, value_enum, default_value = "enabled")]
    pluginval_rtcheck: RtcheckArg,
    /// Skip pluginval.
    #[arg(long)]
    no_pluginval: bool,
    /// Skip validator tests that open the editor (headless CI).
    #[arg(long)]
    skip_gui_tests: bool,
    #[command(flatten)]
    backend: BackendArgs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub(crate) enum RtcheckArg {
    Disabled,
    Enabled,
    Relaxed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub(crate) enum ValidateCheckArg {
    BuildArtifacts,
    ExternalValidators,
}

/// Regenerate params.lock and src-gui/src/nova.generated.ts from plugin.toml.
#[derive(Debug, Clone, Args)]
pub struct CodegenArgs {
    #[command(flatten)]
    packages: PackagesArgs,
}

impl CodegenArgs {
    /// Codegen for one package.
    pub fn package(name: &str) -> Self {
        Self {
            packages: PackagesArgs::one(name),
        }
    }

    /// The package `-p` named; `None` for `--all` or the workspace's only one.
    pub fn selected_package(&self) -> Option<&str> {
        self.packages.package.as_deref()
    }

    /// Whether `--all` was given.
    pub fn all(&self) -> bool {
        self.packages.all
    }
}

impl BuildArgs {
    /// Only the CLAP bundle (what `nova render` loads): no CMake needed.
    pub fn clap_only(package: &str, release: bool) -> Self {
        Self::of(package, release, vec![Target::Clap])
    }

    /// A release build of every format the package declares.
    pub fn release_all(package: &str) -> Self {
        Self::of(package, true, Vec::new())
    }

    fn of(package: &str, release: bool, target: Vec<Target>) -> Self {
        Self {
            packages: PackagesArgs::one(package),
            release,
            clean: false,
            plan: PlanArgs::default(),
            target,
            plugin_id: None,
            features: Vec::new(),
            symbols: false,
            platform: None,
            backend: BackendArgs::default(),
        }
    }
}

/// Build the standalone app and run it.
#[derive(Debug, Clone, Args)]
pub struct LaunchArgs {
    #[command(flatten)]
    package: PackageArg,
    /// Run the release build (default: the debug build).
    #[arg(long)]
    release: bool,
    /// The plugin to run, by ID (packages with several plugins).
    #[arg(long)]
    plugin_id: Option<String>,
    #[command(flatten)]
    backend: BackendArgs,
}

/// Remove Nova's build outputs from the Cargo target folder.
#[derive(Debug, Clone, Args)]
pub struct CleanArgs {
    #[command(flatten)]
    packages: PackagesArgs,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum InstallScopeArg {
    Default,
    User,
    System,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum UninstallScopeArg {
    All,
    User,
    System,
}

impl From<InstallScopeArg> for InstallScope {
    fn from(scope: InstallScopeArg) -> Self {
        match scope {
            InstallScopeArg::Default => Self::Default,
            InstallScopeArg::User => Self::User,
            InstallScopeArg::System => Self::System,
        }
    }
}

impl From<UninstallScopeArg> for UninstallScope {
    fn from(scope: UninstallScopeArg) -> Self {
        match scope {
            UninstallScopeArg::All => Self::All,
            UninstallScopeArg::User => Self::User,
            UninstallScopeArg::System => Self::System,
        }
    }
}

#[derive(Debug, Clone)]
enum TaskKind {
    Clean,
    BuildGui,
    BuildRustDefault,
    BuildRustStandalone,
    PackageClap,
    BuildEditorHelper,
    BuildHostHelper,
    ConfigureWrapperPlugins {
        vst3: bool,
        au: bool,
    },
    ConfigureWrapperAax,
    ConfigureWrapperStandalone,
    BuildVst3Bundle,
    BuildVst3Native,
    BuildAuNative,
    BuildAaxNative,
    BuildAuv3Native,
    BuildStandaloneNative {
        plugin_id: Option<String>,
    },
    BuildAuBundle,
    BuildAaxBundle,
    BuildStandaloneBundle {
        plugin_id: Option<String>,
    },
    LaunchStandalone {
        plugin_id: Option<String>,
    },
    CheckInstallScope {
        target: PluginTarget,
        scope: InstallScope,
    },
    InstallBundle {
        target: PluginTarget,
        scope: InstallScope,
    },
    UninstallBundle {
        target: PluginTarget,
        scope: UninstallScope,
        dry_run: bool,
    },
    ValidateBundle {
        target: ValidateTarget,
        /// The validators' versions and options for this run.
        validators: Arc<ExternalValidatorConfig>,
    },
}

impl TaskKind {
    fn label(&self) -> String {
        match self {
            Self::Clean => "clean generated artifacts".to_string(),
            Self::BuildGui => "build GUI".to_string(),
            Self::BuildRustDefault => "build Rust plugin library".to_string(),
            Self::BuildRustStandalone => "build Rust standalone library".to_string(),
            Self::PackageClap => "package CLAP bundle".to_string(),
            Self::BuildEditorHelper => "build editor helper".to_string(),
            Self::BuildHostHelper => "build plugin-hosting helper".to_string(),
            Self::ConfigureWrapperPlugins { vst3, au } => {
                let mut formats = Vec::new();
                if *vst3 {
                    formats.push("VST3");
                }
                if *au {
                    formats.push("AU");
                }
                format!("configure clap-wrapper ({})", formats.join(", "))
            }
            Self::ConfigureWrapperAax => "configure clap-wrapper (AAX)".to_string(),
            Self::ConfigureWrapperStandalone => "configure clap-wrapper (standalone)".to_string(),
            Self::BuildVst3Bundle => "build VST3 bundle".to_string(),
            Self::BuildVst3Native => "build native VST3 bundle".to_string(),
            Self::BuildAuNative => "build native AU bundle".to_string(),
            Self::BuildAaxNative => "build native AAX bundle".to_string(),
            Self::BuildAuv3Native => "build AUv3 app extension and container app".to_string(),
            Self::BuildStandaloneNative { plugin_id } => match plugin_id {
                Some(id) => format!("build native standalone app for {id}"),
                None => "build native standalone apps".to_string(),
            },
            Self::BuildAuBundle => "build AU bundle".to_string(),
            Self::BuildAaxBundle => "build AAX bundle".to_string(),
            Self::BuildStandaloneBundle { plugin_id } => match plugin_id {
                Some(plugin_id) => format!("build standalone artifact ({plugin_id})"),
                None => "build standalone artifact".to_string(),
            },
            Self::LaunchStandalone { plugin_id } => match plugin_id {
                Some(plugin_id) => format!("launch standalone artifact ({plugin_id})"),
                None => "launch standalone artifact".to_string(),
            },
            Self::CheckInstallScope { target, scope } => {
                format!("check install scope for {} ({scope:?})", target.display())
            }
            Self::InstallBundle { target, scope } => {
                format!("install {} ({scope:?})", target.display())
            }
            Self::UninstallBundle {
                target, dry_run, ..
            } => {
                if *dry_run {
                    format!("plan uninstall {}", target.display())
                } else {
                    format!("uninstall {}", target.display())
                }
            }
            Self::ValidateBundle { target, .. } => format!("validate {}", target.display()),
        }
    }
}

fn execute_package_plan(
    ctx: &BuildContext,
    profile: BuildProfile,
    graph: TaskPlan,
    dry_run: bool,
    policy: FailurePolicy,
) -> Result<()> {
    Ok(execute_plan(
        graph,
        dry_run,
        policy,
        |kind| kind.label(),
        |kind| run_task(ctx, profile, kind),
    )?)
}

fn run_task(ctx: &BuildContext, profile: BuildProfile, kind: &TaskKind) -> Result<TaskOutcome> {
    match kind {
        TaskKind::Clean => completed(clean(ctx)),
        TaskKind::BuildGui => build_gui(ctx),
        TaskKind::BuildRustDefault => {
            completed(build_rust_plugin(ctx, profile, RustPluginBuild::Default))
        }
        TaskKind::BuildRustStandalone => {
            completed(build_rust_plugin(ctx, profile, RustPluginBuild::Standalone))
        }
        TaskKind::PackageClap => completed(package_clap(ctx, profile)),
        TaskKind::BuildEditorHelper => completed(build_editor_helper(ctx, profile)),
        TaskKind::BuildHostHelper => completed(build_host_helper(ctx, profile)),
        TaskKind::ConfigureWrapperPlugins { vst3, au } => configure_wrapper(
            ctx,
            profile,
            WrapperBuild::Plugins {
                vst3: *vst3,
                au: *au,
            },
        ),
        TaskKind::ConfigureWrapperAax => configure_wrapper(ctx, profile, WrapperBuild::Aax),
        TaskKind::ConfigureWrapperStandalone => {
            configure_wrapper(ctx, profile, WrapperBuild::Standalone)
        }
        TaskKind::BuildVst3Bundle => completed(build_wrapper_target(
            ctx,
            profile,
            WrapperBuild::Plugins {
                vst3: true,
                au: false,
            },
            WrapperTarget::Vst3,
            None,
        )),
        TaskKind::BuildVst3Native => completed(build_native_vst3(ctx, profile)),
        TaskKind::BuildAuNative => completed(build_native_au(ctx, profile)),
        TaskKind::BuildAaxNative => completed(build_native_aax(ctx, profile)),
        TaskKind::BuildAuv3Native => completed(build_native_auv3(ctx, profile)),
        TaskKind::BuildStandaloneNative { plugin_id } => {
            completed(build_native_standalone(ctx, profile, plugin_id.as_deref()))
        }
        TaskKind::BuildAuBundle => completed(build_wrapper_target(
            ctx,
            profile,
            WrapperBuild::Plugins {
                vst3: false,
                au: true,
            },
            WrapperTarget::Au,
            None,
        )),
        TaskKind::BuildAaxBundle => completed(build_wrapper_target(
            ctx,
            profile,
            WrapperBuild::Aax,
            WrapperTarget::Aax,
            None,
        )),
        TaskKind::BuildStandaloneBundle { plugin_id } => completed(build_wrapper_target(
            ctx,
            profile,
            WrapperBuild::Standalone,
            WrapperTarget::Standalone,
            plugin_id.as_deref(),
        )),
        TaskKind::LaunchStandalone { plugin_id } => {
            completed(launch(ctx, profile, plugin_id.as_deref()))
        }
        TaskKind::CheckInstallScope { target, scope } => {
            completed(check_install_dir(ctx, *scope, target.format()))
        }
        TaskKind::InstallBundle { target, scope } => {
            completed(install_plugin_target(ctx, profile, *scope, *target))
        }
        TaskKind::UninstallBundle {
            target,
            scope,
            dry_run,
        } => {
            let found = uninstall_plugin_target(ctx, *scope, *target, *dry_run)?;
            println!("  {}", uninstall_summary(*target, found, *dry_run));
            Ok(TaskOutcome::Completed)
        }
        TaskKind::ValidateBundle { target, validators } => {
            completed(validate_plugin_target(ctx, profile, *target, validators))
        }
    }
}

fn completed(result: Result<()>) -> Result<TaskOutcome> {
    // Operations that can't skip still return an outcome, so the workflow alone reports
    // the task's result.
    result.map(|()| TaskOutcome::Completed)
}

fn execute_build(config: &BuildConfig, args: BuildArgs) -> Result<()> {
    for package in args.packages.select(config)? {
        let ctx = args
            .backend
            .apply(BuildContext::new(config, &package)?)
            .with_cargo_features(args.features.clone())
            .with_symbols(args.symbols)
            .with_auv3_platform(args.platform.unwrap_or_default());
        let profile = BuildProfile::from_release(args.release);
        let targets = resolve_build_targets_from_metadata(&ctx, &args.target)?;
        if args.platform.is_some_and(Auv3Platform::is_ios) && targets != [Target::Auv3] {
            return Err("--platform ios builds only the AUv3: add `-t auv3`".into());
        }
        let artifact_plan =
            build_artifact_plan(&ctx, &targets, args.clean, args.plugin_id.clone(), None);
        execute_package_plan(
            &ctx,
            profile,
            artifact_plan.graph,
            args.plan.dry_run,
            failure_policy(args.plan.continue_on_error),
        )?;
        if !args.plan.dry_run {
            print_build_outputs(&ctx, profile, &targets, args.plugin_id.as_deref())?;
        }
    }
    Ok(())
}

fn execute_install(config: &BuildConfig, args: InstallArgs) -> Result<()> {
    for package in args.packages.select(config)? {
        let ctx = args.backend.apply(BuildContext::new(config, &package)?);
        let profile = BuildProfile::from_release(args.release);
        let targets = resolve_plugin_targets_from_metadata(&ctx, &args.target)?;
        let build_targets = targets
            .iter()
            .map(|target| target.target())
            .collect::<Vec<_>>();
        let scope: InstallScope = args.scope.into();
        let mut artifact_plan =
            build_artifact_plan(&ctx, &build_targets, false, None, Some((&targets, scope)));
        for target in targets {
            let install = artifact_plan.graph.task(
                package_task_id(&ctx, &format!("install-{}", target.id())),
                TaskKind::InstallBundle { target, scope },
            );
            artifact_plan
                .graph
                .depends_on(install, artifact_plan.build_by_target[&target.target()]);
        }
        execute_package_plan(
            &ctx,
            profile,
            artifact_plan.graph,
            args.plan.dry_run,
            failure_policy(args.plan.continue_on_error),
        )?;
    }
    Ok(())
}

fn execute_uninstall(config: &BuildConfig, args: UninstallArgs) -> Result<()> {
    for package in args.packages.select(config)? {
        let ctx = BuildContext::new(config, &package)?;
        let targets = resolve_plugin_targets_from_metadata(&ctx, &args.target)?;
        let mut plan = TaskPlan::new();
        for target in targets {
            plan.task(
                package_task_id(&ctx, &format!("uninstall-{}", target.id())),
                TaskKind::UninstallBundle {
                    target,
                    scope: args.scope.into(),
                    dry_run: args.dry_run,
                },
            );
        }
        // `--dry-run` reaches the tasks themselves, which list what they would remove.
        execute_package_plan(
            &ctx,
            BuildProfile::Debug,
            plan,
            false,
            failure_policy(args.continue_on_error),
        )?;
    }
    Ok(())
}

/// What a `validate` run left behind.
#[derive(Debug)]
pub struct Validation {
    /// The unified report (`nova-validation/1`) of each package whose validators ran, in
    /// the order the packages ran. A failed run still has the reports it got to.
    pub reports: Vec<PathBuf>,
    /// The run's result, with the same errors as [`run`].
    pub outcome: Result<()>,
}

/// Runs `validate` and says which reports it wrote.
pub fn validate(config: &BuildConfig, args: ValidateArgs) -> Validation {
    let mut reports = Vec::new();
    let outcome = execute_validate(config, &args, &mut reports);
    Validation { reports, outcome }
}

fn execute_validate(
    config: &BuildConfig,
    args: &ValidateArgs,
    reports: &mut Vec<PathBuf>,
) -> Result<()> {
    let validators = Arc::new(external_validator_config(args));
    let run_validators = args.runs_external_validators();
    for package in args.packages.select(config)? {
        let ctx = args.backend.apply(BuildContext::new(config, &package)?);
        let profile = BuildProfile::from_release(args.release);
        if !args.plan.dry_run && run_validators {
            reports.push(nova_build_ops::reset_validation_report(&ctx, args.release)?);
        }
        let validate_targets = resolve_validate_targets_from_metadata(&ctx, &args.target)?;
        let build_targets = validate_targets
            .iter()
            .map(|target| target.target())
            .collect::<Vec<_>>();
        let mut artifact_plan = build_artifact_plan(&ctx, &build_targets, false, None, None);
        if run_validators {
            for target in validate_targets {
                let validate = artifact_plan.graph.task(
                    package_task_id(&ctx, &format!("validate-{}", target.id())),
                    TaskKind::ValidateBundle {
                        target,
                        validators: Arc::clone(&validators),
                    },
                );
                if target == ValidateTarget::Au {
                    // auval only sees an installed component.
                    let install = artifact_plan.graph.task(
                        package_task_id(&ctx, "install-au-for-validation"),
                        TaskKind::InstallBundle {
                            target: PluginTarget::Au,
                            scope: InstallScope::User,
                        },
                    );
                    artifact_plan
                        .graph
                        .depends_on(install, artifact_plan.build_by_target[&Target::Au]);
                    artifact_plan.graph.depends_on(validate, install);
                } else {
                    artifact_plan
                        .graph
                        .depends_on(validate, artifact_plan.build_by_target[&target.target()]);
                }
            }
        }
        execute_package_plan(
            &ctx,
            profile,
            artifact_plan.graph,
            args.plan.dry_run,
            failure_policy(args.plan.continue_on_error),
        )?;
    }
    Ok(())
}

impl ValidateArgs {
    /// Artifacts are always built; the validators run unless `--checks` names only
    /// `build-artifacts`.
    fn runs_external_validators(&self) -> bool {
        self.checks.is_empty() || self.checks.contains(&ValidateCheckArg::ExternalValidators)
    }
}

fn execute_codegen(config: &BuildConfig, args: CodegenArgs) -> Result<()> {
    for package in args.packages.select(config)? {
        let ctx = BuildContext::new(config, &package)?;
        match nova_build_ops::run_codegen(&ctx)? {
            TaskOutcome::Completed => println!("codegen: {package}"),
            TaskOutcome::Skipped { reason } => println!("codegen: {package} skipped ({reason})"),
        }
    }
    Ok(())
}

fn execute_launch(config: &BuildConfig, args: LaunchArgs) -> Result<()> {
    let package = select_single_package(config, args.package.name())?;
    let ctx = args.backend.apply(BuildContext::new(config, &package)?);
    let profile = BuildProfile::from_release(args.release);
    let mut artifact_plan = build_artifact_plan(
        &ctx,
        &[Target::Standalone],
        false,
        args.plugin_id.clone(),
        None,
    );
    let launch = artifact_plan.graph.task(
        package_task_id(&ctx, "launch-standalone"),
        TaskKind::LaunchStandalone {
            plugin_id: args.plugin_id,
        },
    );
    artifact_plan
        .graph
        .depends_on(launch, artifact_plan.build_by_target[&Target::Standalone]);
    execute_package_plan(
        &ctx,
        profile,
        artifact_plan.graph,
        false,
        FailurePolicy::FailFast,
    )
}

fn execute_clean(config: &BuildConfig, args: CleanArgs) -> Result<()> {
    for package in args.packages.select(config)? {
        let ctx = BuildContext::new(config, &package)?;
        let mut plan = TaskPlan::new();
        plan.task(package_task_id(&ctx, "clean"), TaskKind::Clean);
        execute_package_plan(
            &ctx,
            BuildProfile::Debug,
            plan,
            false,
            FailurePolicy::FailFast,
        )?;
    }
    Ok(())
}

fn uninstall_summary(target: PluginTarget, found: Uninstalled, dry_run: bool) -> String {
    let Uninstalled { removed, missing } = found;
    let removed_as = if dry_run {
        "would be removed"
    } else {
        "removed"
    };
    format!(
        "Summary: {} {removed} {removed_as}, {missing} not found",
        target.display()
    )
}

/// A target's name inside a task ID, lowercase like the rest of the ID.
trait TargetId {
    fn id(self) -> String;
}

impl TargetId for PluginTarget {
    fn id(self) -> String {
        self.display().to_ascii_lowercase()
    }
}

impl TargetId for ValidateTarget {
    fn id(self) -> String {
        self.display().to_ascii_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_is_lowercase_in_a_task_id() {
        assert_eq!(PluginTarget::Clap.id(), "clap");
        assert_eq!(PluginTarget::Vst3.id(), "vst3");
        assert_eq!(ValidateTarget::Au.id(), "au");
        assert_eq!(ValidateTarget::Aax.id(), "aax");
    }

    #[test]
    fn the_uninstall_summary_says_whether_anything_was_removed() {
        let found = Uninstalled {
            removed: 2,
            missing: 1,
        };
        assert_eq!(
            uninstall_summary(PluginTarget::Vst3, found, false),
            "Summary: VST3 2 removed, 1 not found"
        );
        assert_eq!(
            uninstall_summary(PluginTarget::Vst3, found, true),
            "Summary: VST3 2 would be removed, 1 not found"
        );
    }
}
