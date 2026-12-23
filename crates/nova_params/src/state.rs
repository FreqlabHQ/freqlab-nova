//! The versioned state chunk. One format for every plugin format, so users can switch
//! between CLAP, VST3, AU and AAX and keep their settings.
//!
//! ```json
//! { "nova": 1, "plugin": "com.you.delay", "version": 3,
//!   "params": { "time": 350.0, "mix": 0.4 }, "editor": {...}, "extra": {...} }
//! ```
//!
//! Parameters are stored by string key, never by index or hash, so reordering or adding
//! parameters can't misplace values. Read-only outputs aren't saved or restored. Missing
//! keys load as defaults; unknown keys are ignored. `version` is the plugin's own state
//! version (plugin.toml `state.version`); older chunks pass through the plugin's
//! migrations one version at a time.
//!
//! A choice parameter with `choice_keys` is also saved by choice key
//! (`"choices": {"mode": "saw"}`), so a later version that reorders or inserts choices
//! loads the same choice; chunks without it load by index.
//!
//! [`compress`] wraps a chunk in a small versioned header and zlib for hosts that keep
//! large sessions; [`parse`] reads compressed and plain chunks alike, so turning
//! compression on (or off) never breaks old sessions.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::store::ParamStore;

/// The chunk format this build writes and reads ([`StateChunk::nova`]).
pub const CHUNK_FORMAT: u32 = 1;

/// A saved state, as the JSON in the module documentation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StateChunk {
    /// The chunk format ([`CHUNK_FORMAT`]).
    pub nova: u32,
    /// The ID of the plugin that saved it.
    pub plugin: String,
    /// The plugin's state version when it was saved (plugin.toml `state.version`).
    pub version: u32,
    /// Plain values by parameter key.
    #[serde(default)]
    pub params: BTreeMap<String, f64>,
    /// Persisted editor state (selected page, camera, theme...). Opaque to Rust.
    #[serde(default)]
    pub editor: Value,
    /// Plugin-defined non-parameter state (loaded samples, latency mode...).
    #[serde(default)]
    pub extra: Value,
    /// The choice key of each choice parameter that declares `choice_keys`, by parameter key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub choices: BTreeMap<String, String>,
}

/// The first bytes of a compressed chunk; then the header version (1 byte), the JSON's
/// length (u32, little-endian) and the zlib stream.
pub const COMPRESSED_MAGIC: &[u8; 5] = b"NOVAZ";
/// The compressed header's version this build writes and reads.
pub const COMPRESSED_FORMAT: u8 = 1;
/// The largest state a host session holds, as the bytes the host stores and as the JSON a
/// compressed header may claim. Every format backend refuses a longer stream when it
/// loads (a corrupt or hostile session must not be able to ask for unbounded memory), so
/// [`for_host`] refuses a longer chunk when it is saved.
pub const MAX_STATE_BYTES: usize = 64 << 20;

/// A chunk too long for a host session: it would save and then never load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateTooLarge {
    /// The chunk's length as JSON.
    pub bytes: usize,
    /// The most a session holds ([`MAX_STATE_BYTES`]).
    pub limit: usize,
}

impl std::fmt::Display for StateTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the state is {} bytes and a session holds at most {}; keep large data in a \
             file and save its path",
            self.bytes, self.limit
        )
    }
}

impl std::error::Error for StateTooLarge {}

/// The bytes a host stores for a saved chunk (`save`'s JSON): compressed when `compressed`
/// is set and that is smaller, else the JSON itself.
///
/// # Errors
///
/// [`StateTooLarge`] for a chunk longer than [`MAX_STATE_BYTES`]. Failing the save lets
/// the host tell the user; a longer chunk would be stored and then refused on reopening.
pub fn for_host(json: Vec<u8>, compressed: bool) -> Result<Vec<u8>, StateTooLarge> {
    for_host_up_to(json, compressed, MAX_STATE_BYTES)
}

fn for_host_up_to(json: Vec<u8>, compressed: bool, limit: usize) -> Result<Vec<u8>, StateTooLarge> {
    if json.len() > limit {
        return Err(StateTooLarge {
            bytes: json.len(),
            limit,
        });
    }
    // Data that doesn't compress comes out longer than it went in, and could pass the
    // limit that way: the shorter form is the one to store.
    let packed = compressed
        .then(|| compress_up_to(&json, limit))
        .flatten()
        .filter(|packed| packed.len() < json.len());
    Ok(packed.unwrap_or(json))
}

/// A saved chunk (`save`'s JSON) compressed with zlib behind [`COMPRESSED_MAGIC`], or
/// `None` for a chunk longer than [`MAX_STATE_BYTES`], which nothing loads, compressed or
/// plain.
pub fn compress(json: &[u8]) -> Option<Vec<u8>> {
    compress_up_to(json, MAX_STATE_BYTES)
}

fn compress_up_to(json: &[u8], limit: usize) -> Option<Vec<u8>> {
    if json.len() > limit {
        return None;
    }
    // Within the limit, so the length fits the header's u32.
    let length = u32::try_from(json.len()).ok()?;
    let mut out = Vec::with_capacity(json.len() / 4 + 16);
    out.extend_from_slice(COMPRESSED_MAGIC);
    out.push(COMPRESSED_FORMAT);
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(&miniz_oxide::deflate::compress_to_vec_zlib(json, 6));
    Some(out)
}

/// The chunk's JSON: `bytes` itself when it isn't compressed, else inflated (bounded by
/// the header's length and [`MAX_STATE_BYTES`]).
///
/// # Errors
///
/// [`StateError::TooNewFormat`] for a compressed chunk in a later format than this build
/// writes, and [`StateError::Unrecognised`] for one that is cut short, claims more than
/// [`MAX_STATE_BYTES`], or doesn't inflate to the length its header gives.
pub fn decompress(bytes: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>, StateError> {
    let Some(rest) = bytes.strip_prefix(COMPRESSED_MAGIC.as_slice()) else {
        return Ok(std::borrow::Cow::Borrowed(bytes));
    };
    let (&format, rest) = rest.split_first().ok_or(StateError::Unrecognised)?;
    if format > COMPRESSED_FORMAT {
        return Err(StateError::TooNewFormat {
            saved: u64::from(format),
            current: u32::from(COMPRESSED_FORMAT),
        });
    }
    if rest.len() < 4 {
        return Err(StateError::Unrecognised);
    }
    let (length, stream) = rest.split_at(4);
    let length = u32::from_le_bytes([length[0], length[1], length[2], length[3]]) as usize;
    if length > MAX_STATE_BYTES {
        return Err(StateError::Unrecognised);
    }
    let json = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(stream, length)
        .map_err(|_| StateError::Unrecognised)?;
    if json.len() != length {
        return Err(StateError::Unrecognised);
    }
    Ok(std::borrow::Cow::Owned(json))
}

/// Why a chunk wasn't loaded. The plugin's state is untouched in every case.
#[derive(Debug, PartialEq)]
#[non_exhaustive]
pub enum StateError {
    /// Not JSON, or JSON that isn't a Nova chunk and that the plugin's migration from
    /// version 0 didn't turn into one.
    Unrecognised,
    /// Saved by another plugin ID.
    WrongPlugin(String),
    /// Saved by a newer plugin version than this one understands.
    TooNew {
        /// The chunk's state version.
        saved: u32,
        /// This plugin's state version.
        current: u32,
    },
    /// A Nova chunk in a newer chunk format than this build of Nova reads.
    TooNewFormat {
        /// The chunk's format.
        saved: u64,
        /// The newest format this build reads.
        current: u32,
    },
    /// The plugin's migration refused the chunk.
    Migration {
        /// The version being migrated from.
        from: u32,
        /// Why the migration refused it.
        error: MigrationError,
    },
}

impl std::error::Error for StateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Migration { error, .. } => Some(error),
            _ => None,
        }
    }
}

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unrecognised => write!(f, "unrecognised state"),
            Self::WrongPlugin(id) => write!(f, "state belongs to plugin {id}"),
            Self::TooNew { saved, current } => {
                write!(f, "state version {saved} is newer than {current}")
            }
            Self::TooNewFormat { saved, current } => {
                write!(
                    f,
                    "state chunk format {saved} is newer than this Nova's ({current})"
                )
            }
            Self::Migration { from, error } => {
                write!(f, "migration from version {from} failed: {error}")
            }
        }
    }
}

/// Why a plugin's migration refused a saved state: a message for the log. Converts from
/// text, so a migration writes `Err("no gain in version 1 state".into())`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationError(String);

impl MigrationError {
    /// An error with this message.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for MigrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MigrationError {}

impl From<&str> for MigrationError {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

impl From<String> for MigrationError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

/// Upgrades a chunk (as JSON) from `from` to `from + 1`. Version 0 means JSON that isn't
/// a Nova chunk: a plugin can convert its own earlier JSON state there, by returning an
/// object with `params`. State that isn't JSON is refused before any migration runs.
pub type Migrate<'a> = &'a dyn Fn(u32, &mut Value) -> Result<(), MigrationError>;

/// The [`Migrate`] of a plugin without migrations: refuses every older version.
///
/// # Errors
///
/// Always: a [`MigrationError`] naming the version it was asked to migrate from.
pub fn no_migrations(from: u32, _: &mut Value) -> Result<(), MigrationError> {
    Err(MigrationError::new(format!(
        "no migration from state version {from}"
    )))
}

/// The chunk for `store`'s current values as JSON bytes. `editor` and `extra` are saved
/// as given.
///
/// # Errors
///
/// The serialiser's error when the chunk can't be written as JSON (nothing a store or a
/// [`Value`] holds causes one). Failing the save lets the host tell the user, where an
/// empty chunk would only fail when the session is reopened.
pub fn save(
    store: &ParamStore,
    plugin: &str,
    version: u32,
    editor: Value,
    extra: Value,
) -> Result<Vec<u8>, serde_json::Error> {
    let chunk = StateChunk {
        nova: CHUNK_FORMAT,
        plugin: plugin.to_string(),
        version,
        // Read-only outputs (meters) are the DSP's, not the user's: saving them would make
        // a recalled session differ from the saved one whenever the DSP moved a meter
        // (state-recall checks in clap-validator and auval).
        params: store
            .specs()
            .iter()
            .zip(store.snapshot())
            .filter(|(spec, _)| !spec.readonly)
            .map(|(_, (key, value))| (key.to_string(), value))
            .collect(),
        editor,
        extra,
        choices: store
            .specs()
            .iter()
            .enumerate()
            .filter(|(_, spec)| {
                spec.choice_keys.len() == spec.choices.len() && !spec.choice_keys.is_empty()
            })
            .filter_map(|(index, spec)| {
                let position = (store.get_at(index) - spec.min).round().max(0.0) as usize;
                let choice = spec.choice_keys.get(position)?;
                Some((spec.key.to_string(), (*choice).to_string()))
            })
            .collect(),
    };
    serde_json::to_vec(&chunk)
}

/// Parses and migrates a chunk without touching any store. Validation is all-or-nothing:
/// a chunk that fails leaves the plugin's current state untouched.
///
/// # Errors
///
/// What [`decompress`] refuses, then: [`StateError::Unrecognised`] for bytes that aren't
/// a chunk (and that `migrate` from version 0 doesn't turn into one),
/// [`StateError::WrongPlugin`] for another plugin's chunk, [`StateError::TooNew`] and
/// [`StateError::TooNewFormat`] for a chunk from a later plugin or Nova version, and
/// [`StateError::Migration`] when `migrate` refuses a step.
pub fn parse(
    bytes: &[u8],
    plugin: &str,
    current_version: u32,
    migrate: Migrate<'_>,
) -> Result<StateChunk, StateError> {
    let json = decompress(bytes)?;
    // A chunk this version of the plugin saved needs no migration, so it is read straight
    // into the struct: 25 µs against 41 through `Value` for 256 parameters
    // (`benches/state.rs`). Anything else (an older version, legacy state, a missing
    // field) is read again through `Value`, which migrates: about 70 µs, once per session
    // after an update. Both reads give the same chunk
    // (`equivalence_tests::the_direct_read_matches_the_value_read`).
    if let Ok(chunk) = serde_json::from_slice::<StateChunk>(&json)
        && chunk.nova == CHUNK_FORMAT
        && chunk.version == current_version
    {
        return if chunk.plugin == plugin {
            Ok(chunk)
        } else {
            Err(StateError::WrongPlugin(chunk.plugin))
        };
    }
    parse_value(&json, plugin, current_version, migrate)
}

/// [`parse`] through `serde_json::Value`, migrating from the saved version.
fn parse_value(
    json: &[u8],
    plugin: &str,
    current_version: u32,
    migrate: Migrate<'_>,
) -> Result<StateChunk, StateError> {
    let mut value: Value = serde_json::from_slice(json).map_err(|_| StateError::Unrecognised)?;
    let format = value.get("nova").and_then(Value::as_u64);
    // A chunk from a newer Nova isn't legacy state: running it through the version 0
    // migration and stamping it as this format would misread it.
    if let Some(saved) = format.filter(|saved| *saved > u64::from(CHUNK_FORMAT)) {
        return Err(StateError::TooNewFormat {
            saved,
            current: CHUNK_FORMAT,
        });
    }
    let is_chunk = format == Some(u64::from(CHUNK_FORMAT));
    let mut version = if is_chunk {
        let saved = value.get("version").and_then(Value::as_u64).unwrap_or(0);
        // A version past u32 is newer than anything this plugin can be.
        u32::try_from(saved).map_err(|_| StateError::TooNew {
            saved: u32::MAX,
            current: current_version,
        })?
    } else {
        0
    };
    if version > current_version {
        return Err(StateError::TooNew {
            saved: version,
            current: current_version,
        });
    }
    while version < current_version {
        migrate(version, &mut value).map_err(|error| StateError::Migration {
            from: version,
            error,
        })?;
        version += 1;
    }
    if let Some(object) = value.as_object_mut() {
        object.insert("nova".into(), CHUNK_FORMAT.into());
        object.insert("version".into(), current_version.into());
        object
            .entry("plugin")
            .or_insert_with(|| Value::String(plugin.to_string()));
    }
    let chunk: StateChunk = serde_json::from_value(value).map_err(|_| StateError::Unrecognised)?;
    if chunk.plugin != plugin {
        return Err(StateError::WrongPlugin(chunk.plugin));
    }
    Ok(chunk)
}

/// Applies a parsed chunk's parameters: listed keys are set, missing ones go to defaults.
/// A choice saved by choice key loads as the choice with that key now, wherever it
/// moved; a key that no longer exists falls back to the saved index.
pub fn apply_params(store: &ParamStore, chunk: &StateChunk) {
    for (index, spec) in store.specs().iter().enumerate() {
        // Outputs keep what the DSP last wrote.
        if spec.readonly {
            continue;
        }
        let by_choice_key = chunk.choices.get(spec.key).and_then(|saved| {
            spec.choice_keys
                .iter()
                .position(|known| known == saved)
                .map(|position| spec.min + position as f64)
        });
        let value = by_choice_key
            .or_else(|| chunk.params.get(spec.key).copied())
            .unwrap_or(spec.default);
        store.set_at(index, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ParamKind, ParamSpec};

    static V1: &[ParamSpec] = &[
        ParamSpec {
            choices: &["Saw", "Square"],
            choice_keys: &["saw", "square"],
            ..ParamSpec::new("wave", ParamKind::Choice, 0.0, 1.0, 0.0)
        },
        ParamSpec::new("gain", ParamKind::Float, -60.0, 12.0, 0.0),
    ];
    // Version 2 inserted "Triangle" first: indexes moved, choice keys didn't.
    static V2: &[ParamSpec] = &[
        ParamSpec {
            choices: &["Triangle", "Saw", "Square"],
            choice_keys: &["triangle", "saw", "square"],
            ..ParamSpec::new("wave", ParamKind::Choice, 0.0, 2.0, 0.0)
        },
        ParamSpec::new("gain", ParamKind::Float, -60.0, 12.0, 0.0),
    ];

    #[test]
    fn choices_load_by_key_after_they_move() {
        let old = ParamStore::new(V1);
        old.set_at(0, 1.0); // Square
        let bytes = save(&old, "p", 1, Value::Null, Value::Null).unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains(r#""choices":{"wave":"square"}"#));
        let chunk = parse(&bytes, "p", 1, &no_migrations).unwrap();
        let new = ParamStore::new(V2);
        apply_params(&new, &chunk);
        assert_eq!(new.get_at(0), 2.0, "Square is index 2 now");
        // A chunk without choice keys (an older Nova) loads by index.
        let plain = br#"{"nova":1,"plugin":"p","version":1,"params":{"wave":1.0}}"#;
        apply_params(&new, &parse(plain, "p", 1, &no_migrations).unwrap());
        assert_eq!(new.get_at(0), 1.0);
        // A choice key that no longer exists falls back to the index.
        let gone = br#"{"nova":1,"plugin":"p","version":1,"params":{"wave":0.0},"choices":{"wave":"sine"}}"#;
        apply_params(&new, &parse(gone, "p", 1, &no_migrations).unwrap());
        assert_eq!(new.get_at(0), 0.0);
    }

    #[test]
    fn a_chunk_too_long_to_load_is_refused_when_it_is_saved() {
        // Saving and loading share one limit: whatever is saved loads.
        let json = vec![b' '; 100];
        let packed = compress_up_to(&json, 100).unwrap();
        assert_eq!(decompress(&packed).unwrap().as_ref(), json.as_slice());
        assert!(compress_up_to(&json, 99).is_none());
        assert_eq!(for_host_up_to(json.clone(), true, 100), Ok(packed));
        assert_eq!(for_host_up_to(json.clone(), false, 100), Ok(json.clone()));
        for compressed in [false, true] {
            assert_eq!(
                for_host_up_to(json.clone(), compressed, 99),
                Err(StateTooLarge {
                    bytes: 100,
                    limit: 99
                })
            );
        }
        // Bytes that don't compress would grow past the limit: they are stored plain.
        let noise: Vec<u8> = (0..100_u32)
            .map(|n| (n.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        assert!(compress_up_to(&noise, 100).unwrap().len() > 100);
        assert_eq!(for_host_up_to(noise.clone(), true, 100), Ok(noise));
        // A compressed header claiming more than the limit is refused.
        let mut oversized = COMPRESSED_MAGIC.to_vec();
        oversized.push(COMPRESSED_FORMAT);
        oversized.extend_from_slice(&(MAX_STATE_BYTES as u32 + 1).to_le_bytes());
        assert_eq!(decompress(&oversized), Err(StateError::Unrecognised));
    }

    #[test]
    fn compressed_and_plain_chunks_both_load() {
        let store = ParamStore::new(V1);
        store.set_at(1, -6.0);
        let extra = serde_json::json!({ "table": vec![0.25_f64; 2000] });
        let json = save(&store, "p", 1, Value::Null, extra).unwrap();
        let packed = compress(&json).unwrap();
        assert!(packed.starts_with(COMPRESSED_MAGIC));
        assert!(
            packed.len() * 4 < json.len(),
            "{} vs {}",
            packed.len(),
            json.len()
        );
        for bytes in [&json, &packed] {
            let chunk = parse(bytes, "p", 1, &no_migrations).unwrap();
            assert_eq!(chunk.params["gain"], -6.0);
            assert_eq!(chunk.extra["table"].as_array().map(Vec::len), Some(2000));
        }
        // A newer header, a damaged stream, a lying length: errors, not panics.
        let mut newer = packed.clone();
        newer[5] = 2;
        assert!(matches!(
            parse(&newer, "p", 1, &no_migrations),
            Err(StateError::TooNewFormat { .. })
        ));
        let mut damaged = packed.clone();
        let last = damaged.len() - 3;
        damaged[last] ^= 0xff;
        assert!(parse(&damaged, "p", 1, &no_migrations).is_err());
        let mut lying = packed;
        lying[6..10].copy_from_slice(&(MAX_STATE_BYTES as u32 + 1).to_le_bytes());
        assert_eq!(
            parse(&lying, "p", 1, &no_migrations),
            Err(StateError::Unrecognised)
        );
        assert_eq!(
            parse(b"NOVAZ", "p", 1, &no_migrations),
            Err(StateError::Unrecognised)
        );
    }
}

#[cfg(test)]
mod equivalence_tests {
    //! The direct read in [`parse`] is a shortcut: for any input it must give what the
    //! `Value` read gives.

    use proptest::prelude::*;
    use serde_json::{Map, json};

    use super::*;
    use crate::{ParamKind, ParamSpec};

    /// Bumps a `gain` parameter by 1 per version, so a migrated chunk differs.
    fn bump_gain(from: u32, value: &mut Value) -> Result<(), MigrationError> {
        if from == 0 {
            return Err("no legacy state".into());
        }
        if let Some(gain) = value.pointer_mut("/params/gain")
            && let Some(old) = gain.as_f64()
        {
            *gain = json!(old + 1.0);
        }
        Ok(())
    }

    fn leaf() -> impl Strategy<Value = Value> {
        prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::from),
            any::<i32>().prop_map(Value::from),
            (-1e9_f64..1e9).prop_map(Value::from),
            "[a-z]{0,6}".prop_map(Value::from),
        ]
    }

    fn opaque() -> impl Strategy<Value = Value> {
        leaf().prop_recursive(3, 16, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(Value::from),
                prop::collection::btree_map("[a-z]{1,4}", inner, 0..4)
                    .prop_map(|map| Value::Object(map.into_iter().collect())),
            ]
        })
    }

    /// Chunks as hosts hand them back: well-formed ones from any version, and ones with
    /// fields missing, of the wrong type, or another plugin's.
    fn chunk() -> impl Strategy<Value = Vec<u8>> {
        (
            prop::option::of(prop_oneof![Just(json!(1)), Just(json!(2)), leaf()]),
            prop::option::of(prop_oneof!["p", "q", leaf().prop_map(|v| v.to_string())]),
            prop::option::of(prop_oneof![(0_u64..5).prop_map(Value::from), leaf()]),
            prop::option::of(prop_oneof![
                prop::collection::btree_map("[a-z]{1,5}", -1e6_f64..1e6, 0..8)
                    .prop_map(|params| json!(params)),
                leaf(),
            ]),
            prop::option::of(opaque()),
            prop::option::of(opaque()),
            prop::option::of(prop::collection::btree_map(
                "[a-z]{1,5}",
                "[a-z]{1,5}",
                0..3,
            )),
            any::<bool>(),
        )
            .prop_map(
                |(nova, plugin, version, params, editor, extra, choices, compressed)| {
                    let mut object = Map::new();
                    let mut put = |key: &str, value: Option<Value>| {
                        if let Some(value) = value {
                            object.insert(key.into(), value);
                        }
                    };
                    put("nova", nova);
                    put("plugin", plugin.map(Value::from));
                    put("version", version);
                    put("params", params);
                    put("editor", editor);
                    put("extra", extra);
                    put("choices", choices.map(|choices| json!(choices)));
                    let json = serde_json::to_vec(&Value::Object(object)).unwrap();
                    if compressed {
                        compress(&json).unwrap()
                    } else {
                        json
                    }
                },
            )
    }

    // Hundreds of cases each: too slow for CI's Miri job, which checks the store.
    proptest! {
        #[test]
        #[cfg_attr(miri, ignore)]
        fn the_direct_read_matches_the_value_read(bytes in chunk(), current in 1_u32..4) {
            let json = decompress(&bytes).unwrap();
            prop_assert_eq!(
                parse(&bytes, "p", current, &bump_gain),
                parse_value(&json, "p", current, &bump_gain)
            );
        }

        #[test]
        #[cfg_attr(miri, ignore)]
        fn saved_values_load_back_bit_for_bit(
            gain in -60.0_f64..12.0,
            mix in 0.0_f64..1.0,
            wave in 0_u8..2,
        ) {
            static SPECS: &[ParamSpec] = &[
                ParamSpec::new("gain", ParamKind::Float, -60.0, 12.0, 0.0),
                ParamSpec::new("mix", ParamKind::Float, 0.0, 1.0, 0.5),
                ParamSpec {
                    choices: &["Saw", "Square"],
                    choice_keys: &["saw", "square"],
                    ..ParamSpec::new("wave", ParamKind::Choice, 0.0, 1.0, 0.0)
                },
            ];
            let saved = ParamStore::new(SPECS);
            saved.set_at(0, gain);
            saved.set_at(1, mix);
            saved.set_at(2, f64::from(wave));
            let bytes = save(&saved, "p", 3, json!({"page": 2}), Value::Null).unwrap();
            for bytes in [bytes.clone(), compress(&bytes).unwrap()] {
                let chunk = parse(&bytes, "p", 3, &no_migrations).unwrap();
                let loaded = ParamStore::new(SPECS);
                apply_params(&loaded, &chunk);
                for index in 0..SPECS.len() {
                    prop_assert_eq!(loaded.get_at(index).to_bits(), saved.get_at(index).to_bits());
                }
                prop_assert_eq!(&chunk.editor, &json!({"page": 2}));
            }
        }
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;
    use crate::{ParamKind, ParamSpec};

    static SPECS: &[ParamSpec] = &[
        ParamSpec::new("gain", ParamKind::Float, -60.0, 12.0, 0.0),
        ParamSpec {
            readonly: true,
            ..ParamSpec::new("meter", ParamKind::Float, 0.0, 1.0, 0.0)
        },
    ];

    #[test]
    fn a_non_finite_value_saves_as_a_chunk_that_loads() {
        // Everything a store or a `Value` holds has a JSON form: a non-finite number is null.
        let store = ParamStore::new(SPECS);
        let extra = serde_json::json!({ "ratio": f64::NAN });
        let bytes = save(&store, "p", 1, Value::Null, extra).unwrap();
        assert!(parse(&bytes, "p", 1, &no_migrations).is_ok());
    }

    #[test]
    fn read_only_outputs_are_not_saved_or_restored() {
        let store = ParamStore::new(SPECS);
        store.set_at(1, 0.7);
        let bytes = save(&store, "p", 1, Value::Null, Value::Null).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("meter"));
        // A chunk that has one (an older Nova) doesn't move the meter.
        let old = br#"{"nova":1,"plugin":"p","version":1,"params":{"gain":-3.0,"meter":0.1}}"#;
        apply_params(&store, &parse(old, "p", 1, &no_migrations).unwrap());
        assert_eq!(store.get_at(0), -3.0);
        assert_eq!(store.get_at(1), 0.7);
    }
}
