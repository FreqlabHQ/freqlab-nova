//! The one check for manifest values that become a file or directory name.
//!
//! A plugin's name is its bundles' file name (`<name>.clap`, `<name>.vst3`, the binary
//! inside them, `<name> Standalone.app`), and the build, install and uninstall steps
//! create and delete those paths. A name that is more than one path component
//! (`../../x`), or one a file system refuses, must fail when plugin.toml is read, before
//! anything joins it to a directory.
//!
//! The rule is the strictest of the platforms Nova builds for, so one manifest builds
//! everywhere: what Windows refuses is refused on macOS and Linux too.

use std::fmt;

/// Characters no file name may hold on Windows, besides the separators and controls.
const FORBIDDEN: &[char] = &['<', '>', ':', '"', '|', '?', '*'];

/// Device names Windows reserves, alone or before an extension (`NUL`, `nul.txt`).
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Why a value can't be a file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileNameProblem {
    /// Nothing at all.
    Empty,
    /// `/` or `\`: the value would be several path components.
    Separator(char),
    /// `.` or `..`: the directory itself or its parent.
    DotName,
    /// A space or dot at the start or end. Windows drops trailing ones, so the file made
    /// isn't the file named; a leading space or dot is refused with them so a name never
    /// starts hidden or padded.
    Edge(char),
    /// A control character (below U+0020, or U+007F to U+009F).
    Control(char),
    /// One of `< > : " | ? *`.
    Forbidden(char),
    /// A Windows device name, with or without an extension.
    Reserved,
}

impl fmt::Display for FileNameProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("must not be empty"),
            Self::Separator(c) => write!(f, "must not contain the path separator {c:?}"),
            Self::DotName => f.write_str("must not be \".\" or \"..\""),
            Self::Edge(' ') => f.write_str("must not start or end with a space"),
            Self::Edge(_) => f.write_str("must not start or end with a dot"),
            Self::Control(c) => write!(f, "must not contain the control character {c:?}"),
            Self::Forbidden(c) => {
                write!(f, "must not contain {c:?} (Windows file names can't)")
            }
            Self::Reserved => f.write_str("is a device name Windows reserves (CON, NUL, COM1, …)"),
        }
    }
}

/// Checks that `name` is exactly one path component that every supported file system
/// accepts as written.
///
/// # Errors
///
/// The first [`FileNameProblem`] found: an empty name, `.` or `..`, a separator, control or
/// Windows-forbidden character, a space or dot at either end, or a Windows device name.
pub fn check_file_name(name: &str) -> Result<(), FileNameProblem> {
    if name.is_empty() {
        return Err(FileNameProblem::Empty);
    }
    if name == "." || name == ".." {
        return Err(FileNameProblem::DotName);
    }
    for c in name.chars() {
        if matches!(c, '/' | '\\') {
            return Err(FileNameProblem::Separator(c));
        }
        if c.is_control() {
            return Err(FileNameProblem::Control(c));
        }
        if FORBIDDEN.contains(&c) {
            return Err(FileNameProblem::Forbidden(c));
        }
    }
    let edges = [name.chars().next(), name.chars().next_back()];
    if let Some(c) = edges.into_iter().flatten().find(|c| matches!(c, ' ' | '.')) {
        return Err(FileNameProblem::Edge(c));
    }
    // Windows resolves `NUL.txt` and `nul .txt` to the device too: the name up to the
    // first dot, less trailing spaces, is what it compares.
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    if RESERVED
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(stem))
    {
        return Err(FileNameProblem::Reserved);
    }
    Ok(())
}

/// [`check_file_name`] for the plugin.toml value at `key`.
pub(crate) fn check(key: &str, value: &str) -> crate::Result<()> {
    check_file_name(value).map_err(|problem| {
        crate::invalid(
            key,
            format_args!("{value:?} {problem} (it becomes a file name)"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_product_names_pass() {
        for name in [
            "Space Delay",
            "Nova Gain",
            "Röhre 2",
            "EQ-8 (Mk II)",
            "Comp1",
            "v1.2 Beta",
            "Console",
            "COM10",
            "Pages.xml",
            "editor@2x.png",
        ] {
            assert_eq!(check_file_name(name), Ok(()), "{name:?}");
        }
    }

    #[test]
    fn names_that_leave_their_folder_are_refused() {
        assert_eq!(
            check_file_name("../../x"),
            Err(FileNameProblem::Separator('/'))
        );
        assert_eq!(check_file_name("a/b"), Err(FileNameProblem::Separator('/')));
        assert_eq!(
            check_file_name("..\\x"),
            Err(FileNameProblem::Separator('\\'))
        );
        assert_eq!(check_file_name("."), Err(FileNameProblem::DotName));
        assert_eq!(check_file_name(".."), Err(FileNameProblem::DotName));
        assert_eq!(check_file_name(""), Err(FileNameProblem::Empty));
    }

    #[test]
    fn spaces_and_dots_at_either_end_are_refused() {
        assert_eq!(check_file_name(" Gain"), Err(FileNameProblem::Edge(' ')));
        assert_eq!(check_file_name("Gain "), Err(FileNameProblem::Edge(' ')));
        assert_eq!(check_file_name(".gain"), Err(FileNameProblem::Edge('.')));
        assert_eq!(check_file_name("Gain."), Err(FileNameProblem::Edge('.')));
        assert_eq!(check_file_name("..."), Err(FileNameProblem::Edge('.')));
        assert_eq!(check_file_name("   "), Err(FileNameProblem::Edge(' ')));
    }

    #[test]
    fn control_characters_are_refused() {
        for c in ['\0', '\n', '\t', '\u{1b}', '\u{7f}', '\u{85}'] {
            assert_eq!(
                check_file_name(&format!("Ga{c}in")),
                Err(FileNameProblem::Control(c))
            );
        }
    }

    #[test]
    fn characters_windows_forbids_are_refused() {
        for c in FORBIDDEN {
            assert_eq!(
                check_file_name(&format!("Ga{c}in")),
                Err(FileNameProblem::Forbidden(*c))
            );
        }
    }

    #[test]
    fn windows_device_names_are_refused_in_any_case_and_with_an_extension() {
        for name in RESERVED {
            assert_eq!(check_file_name(name), Err(FileNameProblem::Reserved));
        }
        for name in ["con", "Nul", "aux.png", "COM1.tar.gz", "lpt9 .xml"] {
            assert_eq!(
                check_file_name(name),
                Err(FileNameProblem::Reserved),
                "{name:?}"
            );
        }
    }

    #[test]
    fn each_problem_says_what_is_wrong() {
        assert!(
            check_file_name("a/b")
                .unwrap_err()
                .to_string()
                .contains("path separator")
        );
        assert!(
            check_file_name("NUL")
                .unwrap_err()
                .to_string()
                .contains("reserves")
        );
    }
}
