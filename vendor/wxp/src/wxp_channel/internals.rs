use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

use super::channel::{CHANNEL_ID_HEADER_NAME, ChannelResponseBody};

/// [Freqlab Nova] The custom scheme large channel payloads are fetched from.
pub const CHANNEL_SCHEME: &str = "wxp-channel";
/// [Freqlab Nova] The request header naming the payload a channel fetch wants.
pub const CHANNEL_ID_HEADER: &str = CHANNEL_ID_HEADER_NAME;

// Process-global handoff buffer for large channel payloads. It is global
// because the custom-protocol handler is a plain closure with no access to
// per-Channel state; the numeric id in the request header is what reconnects a
// fetch to its payload. Entries are removed on fetch (or WebView close), so
// this is a transient handoff, not a cache.
static CHANNEL_DATA_STORE: Lazy<Arc<Mutex<HashMap<u32, ChannelResponseBody>>>> =
    Lazy::new(|| Arc::new(Mutex::new(HashMap::new())));

pub(crate) fn store_channel_data_typed(id: u32, data: ChannelResponseBody) {
    // Large channel payloads are fetched by JS through the custom protocol because they should not
    // be embedded into evaluate_script source.
    CHANNEL_DATA_STORE.lock().insert(id, data);
}

pub(crate) fn fetch_channel_data(id: u32) -> Option<ChannelResponseBody> {
    // Fetch is one-shot: once JS receives the payload, keeping a second copy only leaks memory.
    CHANNEL_DATA_STORE.lock().remove(&id)
}

pub(crate) fn remove_channel_data(id: u32) {
    // Used when the WebView closes before the scheduled fetch can consume the payload.
    CHANNEL_DATA_STORE.lock().remove(&id);
}

/// [Freqlab Nova] A response to a [`CHANNEL_SCHEME`] request, independent of any WebView
/// library's HTTP types.
#[derive(Debug)]
pub struct ChannelFetchResponse {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

/// [Freqlab Nova] Answers one [`CHANNEL_SCHEME`] request: `method` and `path` from its URL,
/// and the value of its [`CHANNEL_ID_HEADER`]. wxp's own WebViews call it from their scheme
/// handler; a WebView in another process forwards its page's requests here.
pub fn respond_to_channel_fetch(
    method: &str,
    path: &str,
    channel_id: Option<&str>,
) -> ChannelFetchResponse {
    // WebView2 (Windows) sends a CORS preflight for this custom protocol;
    // without an explicit OPTIONS response the channel fetch is blocked.
    // Harmless elsewhere, so always answer it.
    if method == "OPTIONS" {
        return ChannelFetchResponse {
            status: 200,
            headers: vec![
                ("Access-Control-Allow-Origin", "*".to_string()),
                (
                    "Access-Control-Allow-Methods",
                    "GET, POST, OPTIONS".to_string(),
                ),
                ("Access-Control-Allow-Headers", "*".to_string()),
                ("Content-Length", "0".to_string()),
            ],
            body: Vec::new(),
        };
    }
    let data = (path == "/fetch")
        .then_some(channel_id)
        .flatten()
        .and_then(|id| id.parse::<u32>().ok())
        .and_then(fetch_channel_data);
    match data {
        Some(data) => channel_data_response(data),
        None => ChannelFetchResponse {
            status: 404,
            headers: vec![("Content-Length", "0".to_string())],
            body: Vec::new(),
        },
    }
}

fn channel_data_response(data: ChannelResponseBody) -> ChannelFetchResponse {
    let (content_type, body) = match data {
        ChannelResponseBody::Json(json) => ("application/json", json.into_bytes()),
        ChannelResponseBody::Raw(bytes) => ("application/octet-stream", bytes),
    };
    ChannelFetchResponse {
        status: 200,
        headers: vec![
            ("Content-Type", content_type.to_string()),
            ("Content-Length", body.len().to_string()),
            ("Access-Control-Allow-Origin", "*".to_string()),
        ],
        body,
    }
}

/// Registers the channel protocol
#[cfg(feature = "webview")]
pub(crate) fn setup_channel_protocol(builder: wry::WebViewBuilder) -> wry::WebViewBuilder {
    builder.with_custom_protocol(CHANNEL_SCHEME.into(), move |_webview, request| {
        let channel_id = request
            .headers()
            .get(CHANNEL_ID_HEADER_NAME)
            .and_then(|value| value.to_str().ok());
        let answer =
            respond_to_channel_fetch(request.method().as_str(), request.uri().path(), channel_id);
        let mut response = wry::http::Response::builder().status(answer.status);
        for (name, value) in answer.headers {
            response = response.header(name, value);
        }
        response
            .body(std::borrow::Cow::Owned(answer.body))
            .unwrap_or_else(|_| {
                wry::http::Response::builder()
                    .status(500)
                    .body(std::borrow::Cow::Borrowed(&b""[..]))
                    .unwrap()
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_data_response_sets_raw_content_length() {
        let response = channel_data_response(ChannelResponseBody::Raw(vec![0, 1, 2, 255]));

        assert_eq!(response.status, 200);
        assert_eq!(
            header(&response, "Content-Type"),
            "application/octet-stream"
        );
        assert_eq!(header(&response, "Content-Length"), "4");
        assert_eq!(response.body, [0, 1, 2, 255]);
    }

    #[test]
    fn channel_data_response_sets_json_content_length() {
        let response =
            channel_data_response(ChannelResponseBody::Json("{\"ok\":true}".to_string()));

        assert_eq!(header(&response, "Content-Type"), "application/json");
        assert_eq!(header(&response, "Content-Length"), "11");
        assert_eq!(response.body, b"{\"ok\":true}");
    }

    #[test]
    fn a_fetch_takes_its_payload_once() {
        store_channel_data_typed(4242, ChannelResponseBody::Raw(vec![9; 3]));
        let first = respond_to_channel_fetch("GET", "/fetch", Some("4242"));
        assert_eq!((first.status, first.body), (200, vec![9; 3]));
        assert_eq!(
            respond_to_channel_fetch("GET", "/fetch", Some("4242")).status,
            404
        );
        assert_eq!(respond_to_channel_fetch("GET", "/fetch", None).status, 404);
        assert_eq!(
            respond_to_channel_fetch("OPTIONS", "/fetch", None).status,
            200
        );
    }

    fn header<'a>(response: &'a ChannelFetchResponse, name: &str) -> &'a str {
        response
            .headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
            .unwrap()
    }
}
