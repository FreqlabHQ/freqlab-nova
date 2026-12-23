//! The rack's state: what it hosts and how, followed by the child's own state.
//!
//! ```text
//! b"NOVARACK" | version: u32 LE (1) | config length: u32 LE | config (JSON) | child state
//! ```
//!
//! The child's state is the rest of the blob, byte for byte as the child saved it, so the
//! rack never has to understand it (and a rack inside a rack nests the same way).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

const MAGIC: &[u8; 8] = b"NOVARACK";
const VERSION: u32 = 1;
const HEADER: usize = MAGIC.len() + 4 + 4;

/// The hosted plugin: its file and its ID within that file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildConfig {
    /// The plugin file or bundle.
    pub path: PathBuf,
    /// The plugin's ID within that file.
    pub id: String,
}

/// The recursion guard's limits (`nova::hosting::NestingLimits`), for a rack at the
/// top of a chain; a rack inside another rack inherits its parent's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// How deep racks may nest.
    pub max_depth: usize,
    /// How many times one plugin may appear in a chain.
    pub max_same_plugin: usize,
}

/// Everything about the rack except the child's own state.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RackConfig {
    /// The hosted plugin, if any.
    pub child: Option<ChildConfig>,
    /// The child parameter the Macro drives, scaled over its range.
    pub map_param: Option<u32>,
    /// The child parameter shown by the rack's Monitor.
    pub monitor_param: Option<u32>,
    /// The Macro's value, 0..1.
    #[serde(rename = "macro")]
    pub macro_value: f64,
    /// The rack's bypass parameter: saved like any parameter, so a host restoring a state
    /// gets the bypass it had (the VST3 validator's bypass persistence test). A state
    /// without it loads as not bypassed.
    pub bypass: bool,
    /// Load the child with this very state (a preset that leads back to itself: what the
    /// recursion guard is for). The child state bytes are then ignored.
    pub child_inherits_state: bool,
    /// The recursion guard's limits; `None` for the defaults.
    pub nesting: Option<Limits>,
}

/// The rack's saved state: its own configuration, then the child's state.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RackState {
    /// The rack's configuration.
    pub config: RackConfig,
    /// The child's state, as the child wrote it.
    pub child_state: Vec<u8>,
}

impl RackState {
    /// The state as bytes: a header, the configuration as JSON, then the child's state.
    ///
    /// # Errors
    ///
    /// When the configuration can't be written as JSON: a child path that isn't UTF-8.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let config = serde_json::to_vec(&self.config)
            .map_err(|error| format!("the rack's configuration can't be saved: {error}"))?;
        let mut bytes = Vec::with_capacity(HEADER + config.len() + self.child_state.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&(config.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&config);
        bytes.extend_from_slice(&self.child_state);
        Ok(bytes)
    }

    /// Reads a state blob. Empty bytes are the default (an empty rack); anything else
    /// must be a rack state of a version this build reads.
    ///
    /// # Errors
    ///
    /// When the bytes aren't a rack state, are cut short, or are of another version: the
    /// message says which.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.is_empty() {
            return Ok(Self::default());
        }
        if bytes.len() < HEADER || &bytes[..MAGIC.len()] != MAGIC {
            return Err("not a Nova Rack state".into());
        }
        let word = |at: usize| {
            let mut word = [0; 4];
            word.copy_from_slice(&bytes[at..at + 4]);
            u32::from_le_bytes(word)
        };
        let version = word(MAGIC.len());
        if version > VERSION {
            return Err(format!(
                "Nova Rack state version {version} is newer than this build"
            ));
        }
        if version < VERSION {
            return Err(format!(
                "Nova Rack state version {version} is older than this build reads"
            ));
        }
        let length = word(MAGIC.len() + 4) as usize;
        let config = bytes
            .get(HEADER..HEADER.saturating_add(length))
            .ok_or("the state ends inside its configuration")?;
        let mut config: RackConfig =
            serde_json::from_slice(config).map_err(|error| error.to_string())?;
        // A hand-edited or damaged state may say anything; the parameter is 0..1.
        config.macro_value = config.macro_value.clamp(0.0, 1.0);
        Ok(Self {
            config,
            child_state: bytes[HEADER + length..].to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_round_trips_and_bad_ones_are_refused() {
        let state = RackState {
            config: RackConfig {
                child: Some(ChildConfig {
                    path: "/plugins/Gain.clap".into(),
                    id: "com.example.gain".into(),
                }),
                map_param: Some(7),
                macro_value: 0.25,
                ..RackConfig::default()
            },
            child_state: vec![1, 2, 3, 0, 255],
        };
        let encoded = state.encode().unwrap();
        assert_eq!(RackState::decode(&encoded).unwrap(), state);
        assert_eq!(RackState::decode(&[]).unwrap(), RackState::default());
        assert!(RackState::decode(b"NOVARACK").is_err());
        let mut truncated = encoded.clone();
        truncated.truncate(HEADER + 3);
        assert!(RackState::decode(&truncated).is_err());
        let mut future = encoded;
        future[8] = 9;
        assert!(RackState::decode(&future).is_err());
    }

    #[test]
    fn the_bypass_is_saved_and_a_state_without_it_loads_unbypassed() {
        let bypassed = RackState {
            config: RackConfig {
                bypass: true,
                ..RackConfig::default()
            },
            child_state: Vec::new(),
        };
        let encoded = bypassed.encode().unwrap();
        assert!(RackState::decode(&encoded).unwrap().config.bypass);
        // A state that doesn't name the bypass.
        let config = br#"{"child":null,"macro":0.5}"#;
        let mut older = MAGIC.to_vec();
        older.extend_from_slice(&VERSION.to_le_bytes());
        older.extend_from_slice(&(config.len() as u32).to_le_bytes());
        older.extend_from_slice(config);
        assert!(!RackState::decode(&older).unwrap().config.bypass);
    }

    /// JSON has no way to write the path, and a state without it couldn't be read back.
    #[cfg(unix)]
    #[test]
    fn a_child_path_that_is_not_utf8_is_an_error_not_an_unreadable_state() {
        use std::os::unix::ffi::OsStrExt;

        let state = RackState {
            config: RackConfig {
                child: Some(ChildConfig {
                    path: std::ffi::OsStr::from_bytes(b"/plugins/\xff.clap").into(),
                    id: "com.example.gain".into(),
                }),
                ..RackConfig::default()
            },
            child_state: Vec::new(),
        };
        let error = state.encode().unwrap_err();
        assert!(
            error.starts_with("the rack's configuration can't be saved: "),
            "{error}"
        );
    }

    #[test]
    fn a_state_of_another_version_says_which_side_is_behind() {
        let versioned = |version: u32| {
            let mut bytes = MAGIC.to_vec();
            bytes.extend_from_slice(&version.to_le_bytes());
            bytes.extend_from_slice(&0_u32.to_le_bytes());
            RackState::decode(&bytes).unwrap_err()
        };
        assert_eq!(
            versioned(VERSION + 1),
            "Nova Rack state version 2 is newer than this build"
        );
        assert_eq!(
            versioned(VERSION - 1),
            "Nova Rack state version 0 is older than this build reads"
        );
    }
}
