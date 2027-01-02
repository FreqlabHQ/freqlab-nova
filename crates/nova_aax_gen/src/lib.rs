//! Freqlab Nova's AAX binding generator.
//!
//! The AAX SDK is the developer's own (Avid's licence or the GPL v3), and Nova commits
//! nothing taken from it: no declarations, vtable slot orders, IDs or struct layouts. The
//! one exception is the stem formats and plug-in category bits, numbers Pro Tools stores in
//! sessions and so can never change (`nova_manifest::aax`, and `CLAP_AAX_STEM_*` in the
//! vendored wrapper); they let a plugin's layouts and categories be checked without the
//! SDK. This crate runs at build time against the SDK the developer points at
//! (`NOVA_AAX_SDK`, or `AAX_SDK_ROOT`, which the wrapper backend's build reads too) and
//! writes the bindings into the build's `OUT_DIR`:
//!
//! - the ACF interfaces (vtables of pure virtual methods) and the few plain C++ classes
//!   that cross the boundary (`AAX_IString`, `AAX_IMIDINode`), read by Nova's own header
//!   scanner (`scan.rs`), with the destructor slots and overload order of the target's C++
//!   ABI ([`CxxAbi`]);
//! - the `DEFINE_ACFUID` interface and component IDs, by the same scanner;
//! - the C types, enums, four-character constants and packed structs, by bindgen over the
//!   SDK's own headers (libclang, loaded at run time);
//! - the default master bypass parameter ID, which the wrapper backend's builds store in
//!   sessions and the AAX Library defines in its source.
//!
//! `Interfaces/` and `Interfaces/ACF/` are read, and that one constant from the AAX
//! Library's source; the library is not compiled or linked.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

mod emit;
mod scaling;
mod scan;

/// Generated bindings, and what they say about the SDK.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Bindings {
    /// The Rust source, for `OUT_DIR`.
    pub source: String,
    /// The SDK has the GUI scale factor (`UpdateScalingFactor`, SDK 2.10) in a shape the
    /// backend implements; the bindings alias its interface as `NovaScalingGuiVtbl` and
    /// `NOVA_SCALING_GUI_IID`.
    pub gui_scaling: bool,
    /// Why an SDK that declares the scale factor doesn't get it, for a build warning.
    pub gui_scaling_unsupported: Option<String>,
}

/// The C++ ABI whose vtable rules the plain C++ classes follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CxxAbi {
    /// macOS (and every non-MSVC target): a virtual destructor takes two slots (the
    /// complete-object and the deleting destructor); methods keep declaration order.
    Itanium,
    /// Windows: one scalar deleting destructor slot, and overloaded virtual methods are
    /// grouped at the first one's position in reverse declaration order.
    Msvc,
}

impl CxxAbi {
    /// The ABI of the target a build script compiles for (`CARGO_CFG_TARGET_ENV`).
    pub fn for_target_env(target_env: &str) -> Self {
        if target_env == "msvc" {
            Self::Msvc
        } else {
            Self::Itanium
        }
    }
}

/// Why generating failed.
#[derive(Debug)]
pub struct GenError {
    kind: GenErrorKind,
    message: String,
}

/// What kind of failure a [`GenError`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum GenErrorKind {
    /// No SDK at the configured path.
    SdkMissing,
    /// A header the generator reads is missing or unreadable.
    Io,
    /// A header has a shape the scanner doesn't read (likely a newer SDK).
    Scan,
    /// bindgen or libclang failed.
    Bindgen,
}

impl GenError {
    /// Which step failed.
    pub fn kind(&self) -> GenErrorKind {
        self.kind
    }

    fn scan(message: impl Into<String>) -> Self {
        Self {
            kind: GenErrorKind::Scan,
            message: message.into(),
        }
    }

    fn header(file: &str, message: impl fmt::Display) -> Self {
        Self::scan(format!("{file}: {message}"))
    }
}

impl fmt::Display for GenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for GenError {}

/// The environment variables naming the SDK, in the order they are read.
pub const SDK_ENV: [&str; 2] = ["NOVA_AAX_SDK", "AAX_SDK_ROOT"];

/// The SDK root named by [`SDK_ENV`], if any is set (it isn't checked).
pub fn sdk_from_env() -> Option<PathBuf> {
    SDK_ENV
        .iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Checks that `root` is an AAX SDK (it has `Interfaces/AAX.h` and `Interfaces/ACF`).
///
/// # Errors
///
/// [`GenErrorKind::SdkMissing`] when either of those is missing.
pub fn check_sdk(root: &Path) -> Result<(), GenError> {
    let interfaces = root.join("Interfaces");
    if interfaces.join("AAX.h").is_file() && interfaces.join("ACF").is_dir() {
        Ok(())
    } else {
        Err(GenError {
            kind: GenErrorKind::SdkMissing,
            message: format!(
                "no AAX SDK at {} (Interfaces/AAX.h and Interfaces/ACF were not found). Set {} to the AAX SDK from Avid's developer portal; Nova never downloads or bundles it.",
                root.display(),
                SDK_ENV[0]
            ),
        })
    }
}

/// What to generate from.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Config {
    /// The AAX SDK's root directory.
    pub sdk_root: PathBuf,
    /// The C++ ABI of the build's target.
    pub abi: CxxAbi,
    /// Extra arguments for libclang (a sysroot, a target).
    pub clang_args: Vec<String>,
}

impl Config {
    /// The SDK at `sdk_root`, for a target with `abi`, with no extra libclang arguments.
    pub fn new(sdk_root: impl Into<PathBuf>, abi: CxxAbi) -> Self {
        Self {
            sdk_root: sdk_root.into(),
            abi,
            clang_args: Vec::new(),
        }
    }
}

/// The headers whose classes and UIDs the scanner reads, relative to `Interfaces/`.
fn scanned_headers(interfaces: &Path) -> Result<Vec<PathBuf>, GenError> {
    let mut headers = vec![
        interfaces.join("ACF/acfunknown.h"),
        interfaces.join("ACF/acfbaseapi.h"),
        interfaces.join("ACF/acfuids.h"),
        interfaces.join("AAX_UIDs.h"),
        // Plain C++ classes passed across the boundary.
        interfaces.join("AAX_IString.h"),
        interfaces.join("AAX_IMIDINode.h"),
    ];
    let mut acf: Vec<PathBuf> = std::fs::read_dir(interfaces)
        .map_err(|error| io_error(interfaces, &error))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("AAX_IACF") && name.ends_with(".h"))
        })
        .collect();
    acf.sort();
    headers.extend(acf);
    Ok(headers)
}

/// The C headers bindgen reads: types, enums, errors, properties, callbacks.
const BINDGEN_HEADERS: &[&str] = &[
    "acfbasetypes.h",
    "acfresult.h",
    "AAX.h",
    "AAX_Callbacks.h",
    "AAX_GUITypes.h",
    "AAX_TransportTypes.h",
    "AAX_Enums.h",
    "AAX_Errors.h",
    "AAX_Properties.h",
];

/// The ACF result codes. Each is built from a function-like macro bindgen can't evaluate on
/// its own, so libclang evaluates it as an `ACFRESULT` constant (the type ACF methods
/// return) and it is emitted under its own name.
const EVALUATED_MACROS: &[&str] = &[
    "ACF_OK",
    "ACF_FALSE",
    "ACF_E_UNEXPECTED",
    "ACF_E_NOTIMPL",
    "ACF_E_OUTOFMEMORY",
    "ACF_E_INVALIDARG",
    "ACF_E_NOINTERFACE",
    "ACF_E_POINTER",
    "ACF_E_FAIL",
];

/// The AAX Library source that defines the master bypass ID, relative to the SDK root.
pub const MASTER_BYPASS_SOURCE: &str = "Libs/AAXLibrary/source/AAX_CEffectParameters.cpp";

/// The library's default ID for the master bypass parameter, emitted under its own name.
const MASTER_BYPASS_ID: &str = "cDefaultMasterBypassID";

/// Prefix of the constants that carry [`EVALUATED_MACROS`] through bindgen.
const EVAL_PREFIX: &str = "nova_aax_eval_";

fn io_error(path: &Path, error: &std::io::Error) -> GenError {
    GenError {
        kind: GenErrorKind::Io,
        message: format!("{}: {error}", path.display()),
    }
}

/// Generates the bindings and returns them as Rust source.
///
/// # Errors
///
/// - [`GenErrorKind::SdkMissing`]: `config.sdk_root` isn't an AAX SDK ([`check_sdk`]).
/// - [`GenErrorKind::Io`]: an interface header or [`MASTER_BYPASS_SOURCE`] can't be read.
/// - [`GenErrorKind::Scan`]: a header has a shape the scanner doesn't read, `IACFUnknown` or
///   a base class isn't found, or the master bypass ID has no string definition.
/// - [`GenErrorKind::Bindgen`]: bindgen or libclang failed on the SDK's types.
pub fn generate(config: &Config) -> Result<Bindings, GenError> {
    check_sdk(&config.sdk_root)?;
    let interfaces = config.sdk_root.join("Interfaces");
    let mut classes = Vec::new();
    let mut uids = Vec::new();
    let mut forward = BTreeSet::new();
    let headers = scanned_headers(&interfaces)?;
    for header in &headers {
        let source = std::fs::read_to_string(header).map_err(|error| io_error(header, &error))?;
        let name = header
            .strip_prefix(&interfaces)
            .unwrap_or(header)
            .display()
            .to_string();
        let scanned = scan::scan_header(&name, &source)?;
        classes.extend(scanned.classes);
        uids.extend(scanned.uids);
        forward.extend(scanned.forward_classes);
    }
    if !classes.iter().any(|class| class.name == "IACFUnknown") {
        return Err(GenError::scan(
            "IACFUnknown wasn't found in ACF/acfunknown.h: is this an AAX SDK?",
        ));
    }
    let class_names: BTreeSet<String> = classes
        .iter()
        .map(|class| class.name.clone())
        .chain(forward.iter().cloned())
        .collect();
    let uid_names: BTreeSet<String> = uids.iter().map(|uid| uid.name.clone()).collect();
    let types = bindgen_types(config, &interfaces, &headers, &class_names, &uid_names)?;
    let interfaces_rs = emit::interfaces(&classes, &forward, &uids, config.abi)?;
    let master_bypass = master_bypass_id(&config.sdk_root)?;
    let (scaling_rs, gui_scaling_unsupported) = match scaling::find(&classes, &uid_names) {
        scaling::Scaling::Found { class, iid } => (scaling::aliases(&class, &iid), None),
        scaling::Scaling::Absent => (String::new(), None),
        scaling::Scaling::Unsupported(why) => (String::new(), Some(why)),
    };
    let source = format!(
        "// Generated by nova_aax_gen from the AAX SDK at {}: do not commit.\n\
         {types}\n{interfaces_rs}\n{scaling_rs}\n\
         pub const {MASTER_BYPASS_ID}: &str = {master_bypass:?};\n",
        config.sdk_root.display()
    );
    Ok(Bindings {
        gui_scaling: !scaling_rs.is_empty(),
        source,
        gui_scaling_unsupported,
    })
}

/// The value the SDK at `sdk_root` gives [`MASTER_BYPASS_ID`].
fn master_bypass_id(sdk_root: &Path) -> Result<String, GenError> {
    let path = sdk_root.join(MASTER_BYPASS_SOURCE);
    let source = std::fs::read_to_string(&path).map_err(|error| GenError {
        kind: GenErrorKind::Io,
        message: format!(
            "{}: {error}. The master bypass parameter's ID is read from the AAX Library's \
             source, which the AAX SDK download includes.",
            path.display()
        ),
    })?;
    string_constant(&source, MASTER_BYPASS_ID)
        .map(str::to_owned)
        .ok_or_else(|| {
            GenError::header(
                MASTER_BYPASS_SOURCE,
                format!("no string definition of {MASTER_BYPASS_ID} was found"),
            )
        })
}

/// The string literal `source` defines the constant `name` as (`name = "..."` outside a
/// line comment), if it does and the literal has no escapes.
fn string_constant<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    let is_identifier = |character: char| character.is_ascii_alphanumeric() || character == '_';
    source.match_indices(name).find_map(|(at, _)| {
        let before = &source[..at];
        let line = &before[before.rfind('\n').map_or(0, |end| end + 1)..];
        if before.ends_with(is_identifier) || line.contains("//") {
            return None;
        }
        let definition = source[at + name.len()..].trim_start().strip_prefix('=')?;
        let literal = definition.trim_start().strip_prefix('"')?;
        let value = &literal[..literal.find('"')?];
        (!value.contains('\\')).then_some(value)
    })
}

fn bindgen_types(
    config: &Config,
    interfaces: &Path,
    scanned: &[PathBuf],
    classes: &BTreeSet<String>,
    uids: &BTreeSet<String>,
) -> Result<String, GenError> {
    let mut wrapper = String::new();
    for header in BINDGEN_HEADERS {
        wrapper.push_str(&format!("#include \"{header}\"\n"));
    }
    // The interface headers declare plain structs and enums of their own (render info,
    // task status, document data IDs); their classes are blocklisted below.
    for header in scanned {
        wrapper.push_str(&format!("#include \"{}\"\n", header.display()));
    }
    for name in EVALUATED_MACROS {
        wrapper.push_str(&format!(
            "static const ACFRESULT {EVAL_PREFIX}{name} = {name};\n"
        ));
    }
    let mut builder = bindgen::Builder::default()
        .header_contents("nova_aax_types.hpp", &wrapper)
        .clang_args(["-x", "c++", "-std=c++17"])
        .clang_arg(format!("-I{}", interfaces.display()))
        .clang_arg(format!("-I{}", interfaces.join("ACF").display()))
        .clang_args(&config.clang_args)
        .allowlist_type("(AAX_|AAE_|acf|_acf|ACF).*")
        .allowlist_var(format!("(AAX_|kAAX_|ACF_|acf|{EVAL_PREFIX}).*"))
        .default_enum_style(bindgen::EnumVariation::Consts)
        // `AAX_eStemFormat_Stereo`, as the SDK spells it.
        .prepend_enum_name(false)
        .parse_callbacks(Box::new(ScopedEnumNames))
        .generate_comments(false)
        .ignore_functions()
        .ignore_methods()
        .size_t_is_usize(true)
        .derive_default(true)
        .layout_tests(true)
        .opaque_type("std::.*")
        .formatter(bindgen::Formatter::Prettyplease);
    // The scanner emits these: bindgen must not.
    for class in classes {
        builder = builder.blocklist_type(regex_escape(class));
    }
    // The UID macro declares each ID as an extern constant; the scanner emits its value.
    for uid in uids {
        builder = builder.blocklist_var(regex_escape(uid));
    }
    // Templates and library helpers that are not part of the ABI.
    builder = builder.blocklist_type("AAX_Component.*");
    let bindings = builder.generate().map_err(|error| GenError {
        kind: GenErrorKind::Bindgen,
        message: format!(
            "bindgen failed on the AAX SDK's headers ({error}). It needs libclang: the Xcode Command Line Tools on macOS, LLVM on Windows (set LIBCLANG_PATH if it isn't found)."
        ),
    })?;
    // Where bindgen also read a macro itself (a plain literal), the evaluated constant,
    // which has the macro's C type, replaces it.
    let source = bindings
        .to_string()
        .lines()
        .filter(|line| {
            !EVALUATED_MACROS
                .iter()
                .any(|name| line.starts_with(&format!("pub const {name}:")))
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(EVALUATED_MACROS.iter().fold(source, |source, name| {
        source.replace(&format!("{EVAL_PREFIX}{name}"), name)
    }))
}

/// Enumerators keep the SDK's spelling, which carries its enum's prefix, except those of
/// scoped enums (`enum class`), whose bare names (`None`) would clash: they get their
/// enum's name in front.
#[derive(Debug)]
struct ScopedEnumNames;

impl bindgen::callbacks::ParseCallbacks for ScopedEnumNames {
    fn enum_variant_name(
        &self,
        enum_name: Option<&str>,
        variant: &str,
        _value: bindgen::callbacks::EnumVariantValue,
    ) -> Option<String> {
        const PREFIXES: [&str; 5] = ["AAX_", "kAAX_", "AAE_", "ACF", "acf"];
        if PREFIXES.iter().any(|prefix| variant.starts_with(prefix)) {
            return None;
        }
        let enum_name = enum_name?.trim_start_matches("enum ");
        Some(format!("{enum_name}_{variant}"))
    }
}

fn regex_escape(name: &str) -> String {
    let mut escaped = String::from("^");
    for character in name.chars() {
        if !character.is_ascii_alphanumeric() && character != '_' {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped.push('$');
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_without_the_sdk_is_refused_with_what_to_set() {
        let error = check_sdk(Path::new("/nonexistent/aax-sdk")).unwrap_err();
        assert_eq!(error.kind(), GenErrorKind::SdkMissing);
        assert!(error.to_string().contains("NOVA_AAX_SDK"), "{error}");
        let config = Config {
            sdk_root: PathBuf::from("/nonexistent/aax-sdk"),
            abi: CxxAbi::Itanium,
            clang_args: Vec::new(),
        };
        assert_eq!(
            generate(&config).unwrap_err().kind(),
            GenErrorKind::SdkMissing
        );
    }

    #[test]
    fn a_string_constant_is_read_from_its_definition() {
        let source = r#"
            extern AAX_CParamID kThing;
            // kThing = "a comment's";
            AAX_CParamID kOtherThing = "Other";
            AAX_CParamID kThing
                = "The Thing";
            AAX_CParamID kEscaped = "a\\"b";
        "#;
        assert_eq!(string_constant(source, "kThing"), Some("The Thing"));
        assert_eq!(string_constant(source, "kOtherThing"), Some("Other"));
        assert_eq!(string_constant(source, "Thing"), None, "a whole name");
        assert_eq!(string_constant(source, "kEscaped"), None);
        assert_eq!(string_constant(source, "kMissing"), None);
    }

    #[test]
    fn a_sdk_without_the_library_source_says_what_is_read_from_it() {
        let error = master_bypass_id(Path::new("/nonexistent/aax-sdk")).unwrap_err();
        assert_eq!(error.kind(), GenErrorKind::Io);
        assert!(error.to_string().contains(MASTER_BYPASS_SOURCE), "{error}");
    }

    #[test]
    fn the_abi_follows_the_target_environment() {
        assert_eq!(CxxAbi::for_target_env("msvc"), CxxAbi::Msvc);
        assert_eq!(CxxAbi::for_target_env("gnu"), CxxAbi::Itanium);
        assert_eq!(CxxAbi::for_target_env(""), CxxAbi::Itanium);
    }

    #[test]
    fn blocklist_patterns_match_one_name_exactly() {
        assert_eq!(regex_escape("AAX_IString"), "^AAX_IString$");
        assert_eq!(regex_escape("A::B"), "^A\\:\\:B$");
    }
}
