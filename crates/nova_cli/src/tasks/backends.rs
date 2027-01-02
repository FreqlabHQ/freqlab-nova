//! `--backend <format>=<native|wrapper>` on the commands that build, install, validate or
//! test a format.

use clap::Args;
use nova_build_ops::BuildContext;

/// `--backend`: which backend builds each format this run, over plugin.toml's choice.
#[derive(Debug, Clone, Default, Args)]
#[command(about = None, long_about = None)]
pub struct BackendArgs {
    /// Which backend builds a format, overriding plugin.toml's `[build] backends`:
    /// `vst3=wrapper,aax=native` (`vst3`, `au`, `standalone` and `aax` have a choice; `auv3`
    /// is always native).
    #[arg(
        long = "backend",
        value_name = "FORMAT=BACKEND",
        value_delimiter = ',',
        value_parser = parse_backend
    )]
    backends: Vec<(String, nova_manifest::Backend)>,
}

impl BackendArgs {
    fn of(&self, format: &str) -> Option<nova_manifest::Backend> {
        self.backends
            .iter()
            .rev()
            .find(|(named, _)| named == format)
            .map(|(_, backend)| *backend)
    }

    /// The VST3 backend `--backend` names (the last one given wins); `None` for
    /// plugin.toml's.
    pub fn vst3(&self) -> Option<nova_manifest::Backend> {
        self.of("vst3")
    }

    /// The AU backend `--backend` names (the last one given wins); `None` for
    /// plugin.toml's.
    pub fn au(&self) -> Option<nova_manifest::Backend> {
        self.of("au")
    }

    /// The standalone app's backend `--backend` names (the last one given wins); `None` for
    /// plugin.toml's.
    pub fn standalone(&self) -> Option<nova_manifest::Backend> {
        self.of("standalone")
    }

    /// `ctx` with every backend this run names; plugin.toml decides the rest.
    pub(super) fn apply(&self, ctx: BuildContext) -> BuildContext {
        ctx.with_vst3_backend(self.vst3())
            .with_au_backend(self.au())
            .with_standalone_backend(self.standalone())
            .with_aax_backend(self.of("aax"))
    }
}

fn parse_backend(value: &str) -> std::result::Result<(String, nova_manifest::Backend), String> {
    let (format, backend) = value
        .split_once('=')
        .ok_or_else(|| format!("{value}: expected <format>=<native|wrapper>, like vst3=wrapper"))?;
    let format = format.trim().to_ascii_lowercase();
    if format == "auv3" {
        return match backend.trim().to_ascii_lowercase().as_str() {
            "native" => Ok((format, nova_manifest::Backend::Native)),
            other => Err(format!("auv3={other}: the AUv3 has only a native backend")),
        };
    }
    if !["vst3", "au", "standalone", "aax"].contains(&format.as_str()) {
        return Err(format!(
            "{format}: only vst3, au, standalone and aax have a native backend"
        ));
    }
    let backend = match backend.trim().to_ascii_lowercase().as_str() {
        "native" => nova_manifest::Backend::Native,
        "wrapper" => nova_manifest::Backend::Wrapper,
        other => return Err(format!("{other}: expected native or wrapper")),
    };
    Ok((format, backend))
}
