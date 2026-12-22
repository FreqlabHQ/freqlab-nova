//! Swappable transports that deliver encoded batches to the page.
//!
//! All three start from the same binary batch (see [`crate::frame`]):
//!
//! - [`SignalEncoding::NumberArray`]: `evaluateJavaScript` with the frames as JSON numbers.
//! - [`SignalEncoding::Base64`]: `evaluateJavaScript` with the batch as a base64 string.
//! - [`SignalEncoding::Fetch`]: the batch is parked in a [`FetchStore`] and the page is told
//!   to `fetch()` it from a custom scheme, for payloads too large for script strings.
//!
//! The page entry point is `window.__novaSignals(encoding, payload)` (see nova-core).

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::Arc;

use base64::Engine;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::frame::{DecodeError, SignalFrame, decode_batch};

/// Custom URL scheme name used by the fetch transport.
pub const FETCH_SCHEME: &str = "nova-signal";

/// How a batch travels to the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum SignalEncoding {
    /// The frames as JSON numbers in a script.
    NumberArray,
    /// The batch as a base64 string in a script.
    Base64,
    /// The batch fetched by the page from a custom scheme.
    Fetch,
}

impl SignalEncoding {
    /// Every encoding.
    pub const ALL: [Self; 3] = [Self::NumberArray, Self::Base64, Self::Fetch];

    /// The name the page and `NOVA_SIGNAL_ENCODING` use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NumberArray => "number-array",
            Self::Base64 => "base64",
            Self::Fetch => "fetch",
        }
    }

    /// The encoding called `value` ([`as_str`](Self::as_str)'s names).
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|encoding| encoding.as_str() == value)
    }
}

/// The default encoding.
pub const DEFAULT_ENCODING: SignalEncoding = SignalEncoding::Base64;

/// Somewhere to evaluate JavaScript. The editor host implements this for its WebView.
///
/// Every script this module builds contains only numbers, the base64 alphabet and the
/// fetch store's own URL, never strings from the page, the host or the user, so nothing
/// injectable reaches the WebView through it.
pub trait ScriptSink {
    /// Queues `script` for the page to run.
    ///
    /// # Errors
    ///
    /// A [`ScriptError`] with the WebView's reason when it can't take the script (it is
    /// closing, or its queue is full); the batch that script carried is then lost.
    fn eval(&self, script: String) -> Result<(), ScriptError>;
}

/// Why a [`ScriptSink`] couldn't take a script: whatever its WebView reports.
pub type ScriptError = Box<dyn std::error::Error + Send + Sync>;

/// Why a batch didn't reach the page.
#[derive(Debug)]
#[non_exhaustive]
pub enum SendError {
    /// The bytes aren't a batch [`encode_batch`](crate::encode_batch) wrote.
    Batch(DecodeError),
    /// The WebView didn't take the script.
    Script(ScriptError),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Batch(error) => write!(f, "not a signal batch: {error}"),
            Self::Script(error) => write!(f, "the page didn't take the batch: {error}"),
        }
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Batch(error) => Some(error),
            Self::Script(error) => Some(error.as_ref()),
        }
    }
}

/// Delivers batches to the page in one [`SignalEncoding`].
pub trait SignalTransport {
    /// The encoding the page is told to expect.
    fn encoding(&self) -> SignalEncoding;
    /// Sends one encoded batch. Must not block on the page.
    ///
    /// # Errors
    ///
    /// A [`SendError`] when the batch didn't reach the page; the caller drops it (the
    /// next batch carries newer frames).
    fn send(&self, batch: &[u8]) -> Result<(), SendError>;
}

/// [`make_transport`] was asked for [`SignalEncoding::Fetch`] without the store the page
/// fetches from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingFetchStore;

impl std::fmt::Display for MissingFetchStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the fetch transport needs a fetch store")
    }
}

impl std::error::Error for MissingFetchStore {}

/// Builds the transport for `encoding`. `fetch` is the store [`SignalEncoding::Fetch`]
/// parks batches in (the other encodings don't use it).
///
/// # Errors
///
/// [`MissingFetchStore`] when `encoding` is [`SignalEncoding::Fetch`] and `fetch` is
/// `None`.
pub fn make_transport<S: ScriptSink + 'static>(
    encoding: SignalEncoding,
    sink: S,
    fetch: Option<FetchStore>,
) -> Result<Box<dyn SignalTransport>, MissingFetchStore> {
    Ok(match encoding {
        SignalEncoding::NumberArray => Box::new(NumberArrayTransport { sink }),
        SignalEncoding::Base64 => Box::new(Base64Transport { sink }),
        SignalEncoding::Fetch => Box::new(FetchTransport {
            sink,
            store: fetch.ok_or(MissingFetchStore)?,
        }),
    })
}

struct Base64Transport<S> {
    sink: S,
}

impl<S: ScriptSink> SignalTransport for Base64Transport<S> {
    fn encoding(&self) -> SignalEncoding {
        SignalEncoding::Base64
    }

    fn send(&self, batch: &[u8]) -> Result<(), SendError> {
        self.sink
            .eval(base64_script(batch))
            .map_err(SendError::Script)
    }
}

struct NumberArrayTransport<S> {
    sink: S,
}

impl<S: ScriptSink> SignalTransport for NumberArrayTransport<S> {
    fn encoding(&self) -> SignalEncoding {
        SignalEncoding::NumberArray
    }

    fn send(&self, batch: &[u8]) -> Result<(), SendError> {
        let frames = decode_batch(batch).map_err(SendError::Batch)?;
        self.sink
            .eval(number_array_script(&frames))
            .map_err(SendError::Script)
    }
}

struct FetchTransport<S> {
    sink: S,
    store: FetchStore,
}

impl<S: ScriptSink> SignalTransport for FetchTransport<S> {
    fn encoding(&self) -> SignalEncoding {
        SignalEncoding::Fetch
    }

    fn send(&self, batch: &[u8]) -> Result<(), SendError> {
        let id = self.store.put(batch.to_vec());
        self.sink
            .eval(format!(
                "window.__novaSignals&&window.__novaSignals(\"fetch\",\"{}\")",
                self.store.url(id)
            ))
            .map_err(SendError::Script)
    }
}

/// The script that hands the page `batch` as a base64 string.
fn base64_script(batch: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(batch);
    let mut script = String::with_capacity(encoded.len() + 64);
    script.push_str("window.__novaSignals&&window.__novaSignals(\"base64\",\"");
    script.push_str(&encoded);
    script.push_str("\")");
    script
}

/// The script that hands the page `frames` as JSON numbers:
/// `[[signalId, kind, sequence, samplePosition, sampleRate, [values...]], ...]`. Values
/// JSON can't hold (NaN, infinities) go as 0.
fn number_array_script(frames: &[SignalFrame]) -> String {
    let values: usize = frames.iter().map(|f| f.data.len()).sum();
    let mut script = String::with_capacity(values * 10 + 96);
    script.push_str("window.__novaSignals&&window.__novaSignals(\"number-array\",[");
    for (index, frame) in frames.iter().enumerate() {
        if index > 0 {
            script.push(',');
        }
        // Writing to a `String` can't fail.
        let _ = write!(
            script,
            "[{},{},{},{},{},[",
            frame.signal_id,
            frame.kind as u8,
            frame.sequence,
            frame.sample_position,
            frame.sample_rate
        );
        for (value_index, value) in frame.data.iter().enumerate() {
            if value_index > 0 {
                script.push(',');
            }
            if value.is_finite() {
                let _ = write!(script, "{value}");
            } else {
                script.push('0');
            }
        }
        script.push_str("]]");
    }
    script.push_str("])");
    script
}

/// Parks batches for the fetch transport. Holds at most `capacity` batches; the oldest is
/// dropped when the page doesn't fetch in time, so the store can't grow without bound.
#[derive(Clone)]
pub struct FetchStore {
    inner: Arc<Mutex<FetchStoreInner>>,
    base_url: Arc<str>,
}

impl std::fmt::Debug for FetchStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FetchStore")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

struct FetchStoreInner {
    next_id: u64,
    capacity: usize,
    pending: VecDeque<(u64, Vec<u8>)>,
    evicted: u64,
}

impl FetchStore {
    /// `base_url` is how the page reaches the custom scheme on this platform, for example
    /// `nova-signal://localhost/` on macOS or `http://nova-signal.localhost/` on Windows
    /// (the editor builds it with `nova_webview::scheme_origin`).
    pub fn new(base_url: impl Into<Arc<str>>, capacity: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FetchStoreInner {
                next_id: 1,
                capacity: capacity.max(1),
                pending: VecDeque::new(),
                evicted: 0,
            })),
            base_url: base_url.into(),
        }
    }

    /// Parks a batch and returns the ID the page fetches it by ([`url`](Self::url)).
    pub fn put(&self, bytes: Vec<u8>) -> u64 {
        let mut inner = self.inner.lock();
        let id = inner.next_id;
        inner.next_id += 1;
        while inner.pending.len() >= inner.capacity {
            inner.pending.pop_front();
            inner.evicted += 1;
        }
        inner.pending.push_back((id, bytes));
        id
    }

    /// Called from the custom-scheme handler. Each batch can be fetched once.
    pub fn take(&self, id: u64) -> Option<Vec<u8>> {
        let mut inner = self.inner.lock();
        let index = inner
            .pending
            .iter()
            .position(|(pending, _)| *pending == id)?;
        inner.pending.remove(index).map(|(_, bytes)| bytes)
    }

    /// Parses the batch ID from a request path such as `/42`.
    pub fn take_path(&self, path: &str) -> Option<Vec<u8>> {
        self.take(path.trim_start_matches('/').parse().ok()?)
    }

    /// Where the page fetches batch `id`.
    pub fn url(&self, id: u64) -> String {
        format!("{}{id}", self.base_url)
    }

    /// Batches dropped because the page didn't fetch them in time.
    pub fn evicted(&self) -> u64 {
        self.inner.lock().evicted
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::SignalKind;
    use crate::frame::{encode_batch, fnv1a_32};

    #[derive(Clone, Default)]
    struct Capture(Rc<RefCell<Vec<String>>>);

    impl ScriptSink for Capture {
        fn eval(&self, script: String) -> Result<(), ScriptError> {
            self.0.borrow_mut().push(script);
            Ok(())
        }
    }

    fn batch() -> Vec<u8> {
        let frame = SignalFrame {
            signal_id: fnv1a_32("x"),
            kind: SignalKind::Fft,
            sequence: 3,
            sample_rate: 48_000.0,
            sample_position: 99,
            data: vec![0.5, 1.0, f32::NAN],
        };
        let mut bytes = Vec::new();
        encode_batch([&frame], &mut bytes);
        bytes
    }

    #[test]
    fn base64_script_carries_the_exact_batch() {
        let capture = Capture::default();
        let transport = make_transport(SignalEncoding::Base64, capture.clone(), None).unwrap();
        transport.send(&batch()).unwrap();
        let script = capture.0.borrow()[0].clone();
        let encoded = script.split('"').nth(3).expect("payload string");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(decoded, batch());
    }

    #[test]
    fn number_array_script_is_valid_json_payload() {
        let capture = Capture::default();
        let transport = make_transport(SignalEncoding::NumberArray, capture.clone(), None).unwrap();
        transport.send(&batch()).unwrap();
        let script = capture.0.borrow()[0].clone();
        let json = script
            .strip_prefix("window.__novaSignals&&window.__novaSignals(\"number-array\",")
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(value[0][0], fnv1a_32("x"));
        assert_eq!(value[0][1], SignalKind::Fft as u8);
        assert_eq!(value[0][2], 3);
        // NaN is not valid JSON; it's sent as 0.
        let data: Vec<f64> = value[0][5]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        assert_eq!(data, vec![0.5, 1.0, 0.0]);
    }

    #[test]
    fn fetch_store_hands_out_each_batch_once_and_evicts_oldest() {
        let store = FetchStore::new("nova-signal://localhost/", 2);
        let capture = Capture::default();
        let transport =
            make_transport(SignalEncoding::Fetch, capture.clone(), Some(store.clone())).unwrap();
        transport.send(&batch()).unwrap();
        assert!(capture.0.borrow()[0].contains("nova-signal://localhost/1"));
        assert_eq!(store.take_path("/1"), Some(batch()));
        assert_eq!(store.take_path("/1"), None);
        store.put(vec![1]);
        store.put(vec![2]);
        store.put(vec![3]);
        assert_eq!(store.evicted(), 1);
        assert_eq!(store.take(2), None, "oldest was evicted");
        assert_eq!(store.take(4), Some(vec![3]));
    }

    #[test]
    fn the_fetch_transport_is_not_built_without_its_store() {
        // A base64 transport in its place would send batches the page was told to fetch.
        let transport = make_transport(SignalEncoding::Fetch, Capture::default(), None);
        assert_eq!(transport.err(), Some(MissingFetchStore));
    }

    #[test]
    fn a_send_reports_what_failed() {
        struct Closed;
        impl ScriptSink for Closed {
            fn eval(&self, _script: String) -> Result<(), ScriptError> {
                Err("the view is gone".into())
            }
        }
        let transport = make_transport(SignalEncoding::NumberArray, Closed, None).unwrap();
        let error = transport.send(b"junk").unwrap_err();
        assert!(matches!(error, SendError::Batch(DecodeError::TooShort)));
        let error = transport.send(&batch()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "the page didn't take the batch: the view is gone"
        );
    }

    #[test]
    fn encodings_parse_from_their_names() {
        for encoding in SignalEncoding::ALL {
            assert_eq!(SignalEncoding::parse(encoding.as_str()), Some(encoding));
        }
        assert_eq!(SignalEncoding::parse("nope"), None);
    }
}
