//! What a build, install or validation acts on: plugin formats, the standalone app, and the
//! platform and CPU it builds for.

use clap::ValueEnum;

use crate::Result;

/// The Rust targets of a universal macOS build, each with the architecture name `lipo`
/// and CMake use for it.
pub const MACOS_UNIVERSAL_TARGETS: [(&str, &str); 2] = [
    ("x86_64-apple-darwin", "x86_64"),
    ("aarch64-apple-darwin", "arm64"),
];

/// Something `nova build` makes: a plugin format, the AUv3 app, or the standalone app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum)]
pub enum Target {
    /// The CLAP bundle.
    Clap,
    /// The VST3 bundle.
    Vst3,
    /// The Audio Unit (v2) component; macOS only.
    Au,
    /// The AUv3 app extension in its container app; built only when asked for.
    Auv3,
    /// The AAX bundle; macOS and Windows only.
    Aax,
    /// The standalone app, which isn't a plugin format.
    Standalone,
}

/// A format a plugin ships in, as plugin.toml's `formats` names it.
pub use nova_manifest::PluginFormat;

impl From<PluginFormat> for Target {
    fn from(format: PluginFormat) -> Self {
        match format {
            PluginFormat::Clap => Self::Clap,
            PluginFormat::Vst3 => Self::Vst3,
            PluginFormat::Au => Self::Au,
            PluginFormat::Aax => Self::Aax,
        }
    }
}

impl Target {
    /// Its name in messages (`"VST3"`, `"AUv3"`).
    pub fn display(self) -> &'static str {
        match self {
            Self::Clap => "CLAP",
            Self::Vst3 => "VST3",
            Self::Au => "AU",
            Self::Auv3 => "AUv3",
            Self::Aax => "AAX",
            Self::Standalone => "Standalone",
        }
    }

    /// The plugin.toml format it builds; `None` for the AUv3 and the standalone app.
    pub fn plugin_format(self) -> Option<PluginFormat> {
        match self {
            Self::Clap => Some(PluginFormat::Clap),
            Self::Vst3 => Some(PluginFormat::Vst3),
            Self::Au => Some(PluginFormat::Au),
            Self::Aax => Some(PluginFormat::Aax),
            Self::Auv3 | Self::Standalone => None,
        }
    }
}

/// The Apple platform an AUv3 is built for (`nova build -t auv3 --platform ...`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, ValueEnum)]
pub enum Auv3Platform {
    /// macOS, the host's own target.
    #[default]
    Macos,
    /// iPhone and iPad (`aarch64-apple-ios`); installing on a device needs a provisioning
    /// profile.
    Ios,
    /// The iOS simulator on Apple silicon (`aarch64-apple-ios-sim`).
    IosSimulator,
}

impl Auv3Platform {
    /// The Rust target, when it isn't the host's own.
    pub fn rust_target(self) -> Option<&'static str> {
        match self {
            Self::Macos => None,
            Self::Ios => Some("aarch64-apple-ios"),
            Self::IosSimulator => Some("aarch64-apple-ios-sim"),
        }
    }

    /// Whether it is iOS: a device or the simulator.
    pub fn is_ios(self) -> bool {
        self != Self::Macos
    }

    /// Its folder under `nova/auv3/<profile>/`.
    pub fn dir_name(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::Ios => "ios",
            Self::IosSimulator => "ios-simulator",
        }
    }

    /// `CFBundleSupportedPlatforms`.
    pub fn bundle_platform(self) -> &'static str {
        match self {
            Self::Macos => "MacOSX",
            Self::Ios => "iPhoneOS",
            Self::IosSimulator => "iPhoneSimulator",
        }
    }

    /// The SDK `xcrun` names.
    pub fn sdk(self) -> &'static str {
        match self {
            Self::Macos => "macosx",
            Self::Ios => "iphoneos",
            Self::IosSimulator => "iphonesimulator",
        }
    }
}

/// A plugin format `nova install` and `nova uninstall` act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum)]
pub enum PluginTarget {
    /// The CLAP bundle.
    Clap,
    /// The VST3 bundle.
    Vst3,
    /// The Audio Unit (v2) component; macOS only.
    Au,
    /// The AAX bundle; macOS and Windows only.
    Aax,
}

impl PluginTarget {
    /// Its name in messages (`"VST3"`).
    pub fn display(self) -> &'static str {
        match self {
            Self::Clap => "CLAP",
            Self::Vst3 => "VST3",
            Self::Au => "AU",
            Self::Aax => "AAX",
        }
    }

    /// The build target that makes it.
    pub fn target(self) -> Target {
        self.format().into()
    }

    /// The plugin.toml format it is.
    pub fn format(self) -> PluginFormat {
        match self {
            Self::Clap => PluginFormat::Clap,
            Self::Vst3 => PluginFormat::Vst3,
            Self::Au => PluginFormat::Au,
            Self::Aax => PluginFormat::Aax,
        }
    }
}

/// A plugin format `nova validate` checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum)]
pub enum ValidateTarget {
    /// The CLAP bundle.
    Clap,
    /// The VST3 bundle.
    Vst3,
    /// The Audio Unit (v2) component; macOS only.
    Au,
    /// The AAX bundle; macOS and Windows only.
    Aax,
}

impl ValidateTarget {
    /// Its name in messages (`"VST3"`).
    pub fn display(self) -> &'static str {
        match self {
            Self::Clap => "CLAP",
            Self::Vst3 => "VST3",
            Self::Au => "AU",
            Self::Aax => "AAX",
        }
    }

    /// The build target that makes it.
    pub fn target(self) -> Target {
        self.format().into()
    }

    /// The plugin.toml format it is.
    pub fn format(self) -> PluginFormat {
        match self {
            Self::Clap => PluginFormat::Clap,
            Self::Vst3 => PluginFormat::Vst3,
            Self::Au => PluginFormat::Au,
            Self::Aax => PluginFormat::Aax,
        }
    }
}

/// The CPU a Windows build is for, from `NOVA_WINDOWS_ARCH` (`x64`, the default, or
/// `arm64`). An ARM64 build runs natively in hosts built for ARM64; hosts built as ARM64EC
/// (REAPER, Cubase) load x64 plug-ins under emulation instead, so a release ships both, in
/// one VST3 bundle (`Contents/x86_64-win` and `Contents/arm64-win`). ARM64EC and Arm64X
/// builds aren't offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsArch {
    /// x86-64, the default.
    X64,
    /// ARM64 (`aarch64-pc-windows-msvc`).
    Arm64,
}

impl WindowsArch {
    /// The environment variable naming the CPU.
    pub const ENV: &'static str = "NOVA_WINDOWS_ARCH";

    /// Parses `NOVA_WINDOWS_ARCH`; unset or empty is x64.
    ///
    /// # Errors
    ///
    /// `value` is `arm64ec` or `arm64x` (not supported) or names no CPU Nova builds for.
    pub fn parse(value: Option<&str>) -> Result<Self> {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            None | Some("") | Some("x64") | Some("x86_64") | Some("amd64") => Ok(Self::X64),
            Some("arm64") | Some("aarch64") => Ok(Self::Arm64),
            Some("arm64ec") | Some("arm64x") => Err(format!(
                "{}={}: not supported; the WebView2 bindings Nova builds on (webview2-com-sys 0.38) have no ARM64EC loader. Build x64 and arm64 and ship both",
                Self::ENV,
                value.unwrap_or_default().trim()
            )
            .into()),
            Some(other) => Err(format!("{}={other}: expected x64 or arm64", Self::ENV).into()),
        }
    }

    /// The Rust target to build for, when it isn't the host's own (x64 Windows).
    pub fn rust_target(self) -> Option<&'static str> {
        match self {
            Self::X64 => None,
            Self::Arm64 => Some("aarch64-pc-windows-msvc"),
        }
    }

    /// The CMake platform (`-A`) for the Visual Studio generators.
    pub fn cmake_platform(self) -> Option<&'static str> {
        match self {
            Self::X64 => None,
            Self::Arm64 => Some("ARM64"),
        }
    }

    /// Where its build output goes beside the x64 build's, so neither overwrites the other.
    pub fn output_namespace(self) -> Option<&'static str> {
        match self {
            Self::X64 => None,
            Self::Arm64 => Some("arm64"),
        }
    }
}

/// The operating system a build runs on and builds for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    /// macOS.
    Macos,
    /// Windows.
    Windows,
    /// Linux.
    Linux,
}

impl Platform {
    /// The platform this binary was compiled for.
    ///
    /// # Errors
    ///
    /// Compiled for an operating system other than macOS, Windows or Linux.
    pub fn detect() -> Result<Self> {
        if cfg!(target_os = "macos") {
            Ok(Self::Macos)
        } else if cfg!(target_os = "windows") {
            Ok(Self::Windows)
        } else if cfg!(target_os = "linux") {
            Ok(Self::Linux)
        } else {
            Err("unsupported operating system".into())
        }
    }

    /// Whether VST3 bundles build here (every supported platform).
    pub fn supports_vst3(self) -> bool {
        matches!(self, Self::Macos | Self::Windows | Self::Linux)
    }

    /// Whether any format the clap-wrapper builds (VST3, AU, AAX) builds here.
    pub fn supports_wrappers(self) -> bool {
        self.supports_vst3() || self.supports_au() || self.supports_aax()
    }

    /// Whether Audio Units build here (macOS only).
    pub fn supports_au(self) -> bool {
        self == Self::Macos
    }

    /// Whether AAX builds here (macOS and Windows).
    pub fn supports_aax(self) -> bool {
        matches!(self, Self::Macos | Self::Windows)
    }

    /// Whether `target` builds here.
    pub fn supports_target(self, target: Target) -> bool {
        match target {
            Target::Clap => true,
            Target::Vst3 => self.supports_vst3(),
            Target::Au | Target::Auv3 => self.supports_au(),
            Target::Aax => self.supports_aax(),
            Target::Standalone => matches!(self, Self::Macos | Self::Windows | Self::Linux),
        }
    }

    /// Its name in messages (`"macOS"`).
    pub fn display(self) -> &'static str {
        match self {
            Self::Macos => "macOS",
            Self::Windows => "Windows",
            Self::Linux => "Linux",
        }
    }

    pub(crate) fn cmake_generator(self) -> Option<&'static str> {
        match self {
            Self::Macos => Some("Xcode"),
            Self::Windows | Self::Linux => None,
        }
    }

    pub(crate) fn dynamic_library_name(self, crate_name: &str) -> String {
        match self {
            Self::Macos => format!("lib{crate_name}.dylib"),
            Self::Windows => format!("{crate_name}.dll"),
            Self::Linux => format!("lib{crate_name}.so"),
        }
    }

    /// The name cargo gives an executable built from `crate_name`.
    pub(crate) fn executable_name(self, crate_name: &str) -> String {
        match self {
            Self::Windows => format!("{crate_name}.exe"),
            Self::Macos | Self::Linux => crate_name.to_string(),
        }
    }

    pub(crate) fn static_library_name(self, crate_name: &str) -> String {
        match self {
            Self::Windows => format!("{crate_name}.lib"),
            Self::Macos | Self::Linux => format!("lib{crate_name}.a"),
        }
    }
}

#[cfg(test)]
mod windows_arch_tests {
    use super::WindowsArch;

    #[test]
    fn windows_builds_are_x64_unless_arm64_is_asked_for() {
        assert_eq!(WindowsArch::parse(None).unwrap(), WindowsArch::X64);
        assert_eq!(WindowsArch::parse(Some(" ")).unwrap(), WindowsArch::X64);
        assert_eq!(WindowsArch::parse(Some("x64")).unwrap(), WindowsArch::X64);
        assert_eq!(
            WindowsArch::parse(Some("ARM64")).unwrap(),
            WindowsArch::Arm64
        );
        assert_eq!(
            WindowsArch::parse(Some("aarch64")).unwrap(),
            WindowsArch::Arm64
        );
        let arm64ec = WindowsArch::parse(Some("arm64ec")).unwrap_err().to_string();
        assert!(arm64ec.contains("not supported;"), "{arm64ec}");
        assert!(WindowsArch::parse(Some("riscv")).is_err());
    }

    #[test]
    fn an_arm64_build_targets_aarch64_and_keeps_its_own_output() {
        let arm64 = WindowsArch::Arm64;
        assert_eq!(arm64.rust_target(), Some("aarch64-pc-windows-msvc"));
        assert_eq!(arm64.cmake_platform(), Some("ARM64"));
        assert_eq!(arm64.output_namespace(), Some("arm64"));
        let x64 = WindowsArch::X64;
        assert_eq!(
            (
                x64.rust_target(),
                x64.cmake_platform(),
                x64.output_namespace()
            ),
            (None, None, None)
        );
    }
}
