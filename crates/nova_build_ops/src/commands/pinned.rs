//! The validators `nova validate` downloads: one release of each, every archive pinned by
//! its SHA-256, and the one routine that fetches them.
//!
//! This table is the only place a validator's version or digest is written in the Rust
//! sources. CI's Linux pluginval job has no toolchain and downloads the same archive with
//! `curl`; a test here fails when `.github/workflows/ci.yml` and the table disagree.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::process::Run;
use crate::targets::Platform;

/// One release of a tool, with the archive each platform downloads.
pub(crate) struct PinnedTool {
    pub(crate) name: &'static str,
    /// The release tag. Changing it means pinning the new archives' digests below.
    pub(crate) version: &'static str,
    /// Where the release's archives are, without the archive name.
    release_url: &'static str,
    macos: PinnedArchive,
    windows: PinnedArchive,
    linux: PinnedArchive,
}

/// A release archive and the digest its bytes must have.
pub(crate) struct PinnedArchive {
    pub(crate) asset: &'static str,
    /// From the GitHub release's asset digests.
    pub(crate) sha256: &'static str,
}

pub(crate) const PLUGINVAL: PinnedTool = PinnedTool {
    name: "pluginval",
    version: "v2.0.0-beta3",
    release_url: "https://github.com/Tracktion/pluginval/releases/download/v2.0.0-beta3",
    macos: PinnedArchive {
        asset: "pluginval_macOS.zip",
        sha256: "d13c260110e9a1d375e9130e79d20439dcdc9f7d0cfcad74a29197dd78d84ac3",
    },
    windows: PinnedArchive {
        asset: "pluginval_Windows.zip",
        sha256: "da158e918b60430c6a5223cd99cc2e746bda604e583258c400898caf4e95c523",
    },
    linux: PinnedArchive {
        asset: "pluginval_Linux.zip",
        sha256: "2e23d311c8c2664457b11be8f6cf4ed29cfdc08765c71c43934a1ed3360f118f",
    },
};

pub(crate) const CLAP_VALIDATOR: PinnedTool = PinnedTool {
    name: "clap-validator",
    version: "0.4.1",
    release_url: "https://github.com/free-audio/clap-validator/releases/download/0.4.1",
    macos: PinnedArchive {
        asset: "clap-validator-0.4.1-127-g152b982-macos-universal.zip",
        sha256: "bbec8cd7d18274e549d5d8c12ece3cec54be966129388dd2e742b9957f2ba9f1",
    },
    windows: PinnedArchive {
        asset: "clap-validator-0.4.1-127-g152b982-windows.zip",
        sha256: "d935c3af0a45c3911ea2e900f4aa5d6709dac82bb485f0c4ce28648ab2cd0c10",
    },
    linux: PinnedArchive {
        asset: "clap-validator-0.4.1-127-g152b982-ubuntu-22.04.zip",
        sha256: "49edadcfb407ea0dd946ce418300e853fbd2660fa4b0d00e4f19ff8eef24ad90",
    },
};

impl PinnedTool {
    pub(crate) fn archive(&self, platform: Platform) -> &PinnedArchive {
        match platform {
            Platform::Macos => &self.macos,
            Platform::Windows => &self.windows,
            Platform::Linux => &self.linux,
        }
    }

    fn url(&self, archive: &PinnedArchive) -> String {
        format!("{}/{}", self.release_url, archive.asset)
    }

    /// The tool's archive for `platform` in `dir`, downloaded unless it is already there,
    /// with its digest checked either way.
    pub(crate) fn fetch(&self, platform: Platform, dir: &Path) -> Result<PathBuf> {
        let archive = self.archive(platform);
        download_pinned(self.name, &self.url(archive), archive, dir)
    }
}

/// The archive at `dir/<asset>`, taken from `url` when it isn't there yet.
///
/// Only bytes with the pinned digest are ever kept: a download is checked before it is
/// written (whole, through `nova_files`), and a file already there that doesn't match
/// (truncated, corrupt or substituted) is removed, so the next run downloads it again.
fn download_pinned(tool: &str, url: &str, archive: &PinnedArchive, dir: &Path) -> Result<PathBuf> {
    let path = dir.join(archive.asset);
    let kept = path.exists();
    let bytes = if kept {
        fs::read(&path)?
    } else {
        let mut curl = Command::new("curl");
        curl.args(["--location", "--fail", "--silent", "--show-error"])
            // A dropped connection or a DNS lookup that fails once shouldn't fail a build.
            .args(["--retry", "3", "--retry-all-errors"])
            .arg(url);
        Run::new(&mut curl).output()?.stdout
    };
    let actual = sha256_hex(&bytes);
    if actual != archive.sha256 {
        let removed = if kept {
            fs::remove_file(&path)?;
            "; removed it"
        } else {
            ""
        };
        return Err(format!(
            "{tool} archive {} has SHA-256 {actual}, expected {}{removed}",
            archive.asset, archive.sha256
        )
        .into());
    }
    if !kept {
        nova_files::write_atomically(&path, &bytes)?;
    }
    Ok(path)
}

/// The command that unpacks the zip archive `archive` into `dir`: `ditto` on macOS, which
/// keeps an app bundle's symlinks and code signature intact; `unzip` on Linux, since GNU
/// tar reads no zip archives; and the bsdtar Windows ships as `tar`, which does.
pub(crate) fn unzip(platform: Platform, archive: &Path, dir: &Path) -> Command {
    let mut command;
    match platform {
        Platform::Macos => {
            command = Command::new("ditto");
            command.args(["-x", "-k"]).arg(archive).arg(dir);
        }
        Platform::Linux => {
            command = Command::new("unzip");
            command.arg("-o").arg(archive).arg("-d").arg(dir);
        }
        Platform::Windows => {
            command = Command::new("tar");
            command.arg("-xf").arg(archive).arg("-C").arg(dir);
        }
    }
    command
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SHA-256 of `b"abc"`.
    const ABC: PinnedArchive = PinnedArchive {
        asset: "tool.zip",
        sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    };

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nova-pinned-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tools")).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_download_is_kept_only_when_its_digest_matches() {
        let dir = scratch("download");
        let tools = dir.join("tools");
        let served = dir.join("served.zip");
        let url = format!("file://{}", served.display());

        fs::write(&served, b"abd").unwrap();
        let error = download_pinned("tool", &url, &ABC, &tools).unwrap_err();
        assert!(
            error.to_string().starts_with(
                "tool archive tool.zip has SHA-256 \
                 a52d159f262b2c6ddb724a61840befc36eb30c88877a4030b65cbe86298449c9, expected ba78"
            ),
            "{error}"
        );
        assert_eq!(names(&tools), [""; 0], "nothing unverified is written");

        fs::write(&served, b"abc").unwrap();
        let path = download_pinned("tool", &url, &ABC, &tools).unwrap();
        assert_eq!(path, tools.join("tool.zip"));
        assert_eq!(fs::read(&path).unwrap(), b"abc");
        assert_eq!(names(&tools), ["tool.zip"]);

        // Already there and whole: used as it is, with no download.
        fs::remove_file(&served).unwrap();
        download_pinned("tool", &url, &ABC, &tools).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_kept_archive_that_no_longer_matches_is_removed() {
        let dir = scratch("stale");
        let tools = dir.join("tools");
        fs::write(tools.join("tool.zip"), b"ab").unwrap();
        let error = download_pinned("tool", "file:///nowhere", &ABC, &tools).unwrap_err();
        assert!(error.to_string().ends_with("; removed it"), "{error}");
        assert_eq!(names(&tools), [""; 0]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ci_downloads_the_pluginval_this_table_pins() {
        let workflow = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci.yml");
        let workflow = fs::read_to_string(workflow).unwrap();
        let archive = PLUGINVAL.archive(Platform::Linux);
        assert!(
            workflow.contains(&PLUGINVAL.url(archive)),
            "the release URL"
        );
        assert!(workflow.contains(archive.sha256), "the digest");
    }

    #[test]
    fn every_archive_is_of_its_tools_release() {
        for tool in [&PLUGINVAL, &CLAP_VALIDATOR] {
            assert!(tool.release_url.ends_with(&format!("/{}", tool.version)));
            for platform in [Platform::Macos, Platform::Windows, Platform::Linux] {
                assert_eq!(tool.archive(platform).sha256.len(), 64);
            }
        }
    }
}
