//! Where the integration tests find their fixtures and put the files they write. Each
//! test file is its own binary (several install a global allocator of their own), so this
//! module is compiled into each.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]
#![allow(dead_code, reason = "each test binary uses only some of these helpers")]

use std::path::PathBuf;

/// `name` in this test process's own folder under the temporary directory.
pub(crate) fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nova-audio-io-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// A checked-in file from `tests/fixtures`.
pub(crate) fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}
