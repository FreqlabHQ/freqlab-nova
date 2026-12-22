//! Embedded UI assets: path resolution, MIME types, security headers and the
//! navigation policy.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::ui_archive::UiArchive;

/// Custom scheme the editor bundle is served from.
pub const ASSET_SCHEME: &str = "nova-plugin";
/// Schemes the page fetches from besides its own origin: wxp's channel and Nova signals.
pub const INTERNAL_FETCH_SCHEMES: [&str; 2] = ["wxp-channel", "nova-signal"];

/// The page origin for a custom scheme on this platform (`http://<scheme>.localhost` on
/// Windows, `<scheme>://localhost` on macOS).
pub fn scheme_origin(scheme: &str) -> String {
    wxp::custom_scheme_origin(scheme)
}

/// Every origin form a custom scheme can take, for policies that must work on all OSes.
fn scheme_origins_all_platforms(scheme: &str) -> [String; 2] {
    [
        format!("{scheme}://localhost"),
        format!("http://{scheme}.localhost"),
    ]
}

/// MIME type by file extension. Unknown extensions are served as octet-stream with
/// `nosniff`, so the WebView never guesses.
pub fn mime_type(path: &str) -> &'static str {
    let extension = path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "ktx2" => "image/ktx2",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" => "audio/ogg",
        "flac" => "audio/flac",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "glb" => "model/gltf-binary",
        "gltf" => "model/gltf+json",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        _ => "application/octet-stream",
    }
}

/// Normalises a request path to a bundle-relative file path. Returns `None` for paths that
/// try to leave the bundle (`..`, absolute or backslash tricks, NUL bytes).
pub fn normalize_path(request_path: &str) -> Option<String> {
    let decoded = percent_decode(request_path)?;
    if decoded.contains('\0') || decoded.contains('\\') {
        return None;
    }
    let mut parts = Vec::new();
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            part if part.contains(':') => return None,
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        return Some("index.html".to_string());
    }
    Some(parts.join("/"))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let hex = bytes.get(index + 1..index + 3)?;
                let value = u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?;
                out.push(value);
                index += 3;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Strict content security policy for the editor page.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContentSecurityPolicy {
    /// Extra origins the page may `fetch`/connect to, from plugin.toml (`ui.allowed_origins`).
    pub allowed_origins: Vec<String>,
    /// Extra origins the page may load images from (`ui.network.images`).
    pub image_origins: Vec<String>,
}

impl ContentSecurityPolicy {
    /// The `Content-Security-Policy` header value: everything from the bundle's own origin,
    /// WebAssembly but no `eval`, inline styles but no inline scripts, no frames, objects or
    /// form posts, plus the extra fetch and image origins.
    pub fn header_value(&self) -> String {
        let mut connect: Vec<String> = vec!["'self'".into()];
        for scheme in INTERNAL_FETCH_SCHEMES {
            connect.extend(scheme_origins_all_platforms(scheme));
        }
        connect.extend(self.allowed_origins.iter().cloned());
        let mut images: Vec<String> = ["'self'", "data:", "blob:"].map(String::from).to_vec();
        images.extend(self.image_origins.iter().cloned());
        [
            "default-src 'self'".to_string(),
            // WebAssembly is allowed for UI helpers (decoders, physics); no eval.
            "script-src 'self' 'wasm-unsafe-eval'".to_string(),
            // CSS-in-JS libraries inject <style>; inline styles are allowed, scripts aren't.
            "style-src 'self' 'unsafe-inline'".to_string(),
            format!("img-src {}", images.join(" ")),
            "font-src 'self' data:".to_string(),
            "media-src 'self' data: blob:".to_string(),
            format!("connect-src {}", connect.join(" ")),
            "worker-src 'self' blob:".to_string(),
            "object-src 'none'".to_string(),
            "base-uri 'self'".to_string(),
            "form-action 'none'".to_string(),
            "frame-src 'none'".to_string(),
        ]
        .join("; ")
    }
}

/// An asset response, independent of the WebView library's HTTP types.
#[derive(Debug)]
pub struct AssetResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response headers (name, value).
    pub headers: Vec<(&'static str, String)>,
    /// The body; borrowed when it comes straight from the embedded bundle.
    pub body: Cow<'static, [u8]>,
}

/// Where the editor bundle comes from.
pub enum AssetSource {
    /// A zip embedded with `include_bytes!` (release builds).
    Zip(&'static [u8]),
    /// A directory on disk (tests and tools).
    Dir(PathBuf),
    /// In-memory files (tests).
    Memory(HashMap<String, Vec<u8>>),
}

/// Serves one editor bundle. Cheap to clone; clones share the archive.
#[derive(Clone)]
pub struct AssetServer {
    inner: Arc<AssetServerInner>,
}

struct AssetServerInner {
    source: AssetSourceState,
    csp: ContentSecurityPolicy,
    csp_header: String,
}

impl std::fmt::Debug for AssetSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Zip(bytes) => f.debug_struct("Zip").field("len", &bytes.len()).finish(),
            Self::Dir(path) => f.debug_tuple("Dir").field(path).finish(),
            Self::Memory(files) => f
                .debug_struct("Memory")
                .field("files", &files.len())
                .finish(),
        }
    }
}

impl std::fmt::Debug for AssetServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let source = match &self.inner.source {
            AssetSourceState::Zip(archive) => format!("zip, {} files", archive.len()),
            AssetSourceState::Dir(path) => format!("directory {}", path.display()),
            AssetSourceState::Memory(files) => format!("memory, {} files", files.len()),
        };
        f.debug_struct("AssetServer")
            .field("source", &source)
            .field("csp", &self.inner.csp)
            .finish_non_exhaustive()
    }
}

enum AssetSourceState {
    Zip(UiArchive<'static>),
    Dir(PathBuf),
    Memory(HashMap<String, Vec<u8>>),
}

impl AssetServer {
    /// A server for `source`, sending `csp` with every HTML file.
    ///
    /// # Errors
    ///
    /// A [`AssetSource::Zip`] that isn't a readable archive (see [`UiArchive::new`]); the
    /// message says why.
    pub fn new(source: AssetSource, csp: &ContentSecurityPolicy) -> Result<Self, String> {
        let source = match source {
            AssetSource::Zip(bytes) => AssetSourceState::Zip(
                UiArchive::new(bytes).map_err(|e| format!("bad UI bundle: {e}"))?,
            ),
            AssetSource::Dir(path) => AssetSourceState::Dir(path),
            AssetSource::Memory(files) => AssetSourceState::Memory(files),
        };
        Ok(Self {
            inner: Arc::new(AssetServerInner {
                source,
                csp: csp.clone(),
                csp_header: csp.header_value(),
            }),
        })
    }

    /// The embedded archive this server reads, for a WebView in another process to serve
    /// itself (`None` for other sources).
    pub fn archive(&self) -> Option<&'static [u8]> {
        match &self.inner.source {
            AssetSourceState::Zip(archive) => Some(archive.bytes()),
            AssetSourceState::Dir(_) | AssetSourceState::Memory(_) => None,
        }
    }

    /// The policy this server sends with HTML files.
    pub fn content_security_policy(&self) -> &ContentSecurityPolicy {
        &self.inner.csp
    }

    fn read(&self, path: &str) -> Option<Cow<'static, [u8]>> {
        match &self.inner.source {
            AssetSourceState::Zip(archive) => match archive.read(path) {
                Ok(contents) => contents,
                Err(error) => {
                    log::error!("UI bundle: can't read {path}: {error}");
                    None
                }
            },
            AssetSourceState::Dir(base) => std::fs::read(base.join(path)).ok().map(Cow::Owned),
            AssetSourceState::Memory(files) => files.get(path).cloned().map(Cow::Owned),
        }
    }

    /// Answers one request. `method` is the HTTP method, `path` the URL path.
    pub fn respond(&self, method: &str, path: &str) -> AssetResponse {
        if method == "OPTIONS" {
            // WebView2 sends a CORS preflight for custom-scheme requests.
            return AssetResponse {
                status: 204,
                headers: vec![
                    ("Access-Control-Allow-Methods", "GET, OPTIONS".into()),
                    ("Access-Control-Allow-Headers", "*".into()),
                ],
                body: Cow::Borrowed(&[]),
            };
        }
        if method != "GET" && method != "HEAD" {
            return text(405, "Method Not Allowed");
        }
        let Some(mut file) = normalize_path(path) else {
            return text(400, "Bad Request");
        };
        let mut body = self.read(&file);
        // Single-page-app fallback: an extension-less path is a client-side route.
        if body.is_none() && !file.rsplit('/').next().unwrap_or("").contains('.') {
            file = "index.html".to_string();
            body = self.read(&file);
        }
        let Some(body) = body else {
            return text(404, "Not Found");
        };
        let content_type = mime_type(&file);
        let mut headers = vec![
            ("Content-Type", content_type.to_string()),
            ("X-Content-Type-Options", "nosniff".to_string()),
            ("Cache-Control", "no-cache".to_string()),
        ];
        if content_type.starts_with("text/html") {
            headers.push(("Content-Security-Policy", self.inner.csp_header.clone()));
        }
        AssetResponse {
            status: 200,
            headers,
            body: if method == "HEAD" {
                Cow::Borrowed(&[])
            } else {
                body
            },
        }
    }
}

fn text(status: u16, message: &'static str) -> AssetResponse {
    AssetResponse {
        status,
        headers: vec![
            ("Content-Type", "text/plain; charset=utf-8".to_string()),
            ("X-Content-Type-Options", "nosniff".to_string()),
        ],
        body: Cow::Borrowed(message.as_bytes()),
    }
}

/// Which top-level navigations the editor allows. Everything else is blocked.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NavigationPolicy {
    allowed_origins: Vec<String>,
}

impl NavigationPolicy {
    /// `page_origin` is where the bundle is served from (the custom scheme or, in debug
    /// builds, the Vite dev server); `extra` comes from plugin.toml `ui.allowed_origins`.
    pub fn new(page_origin: &str, extra: &[String]) -> Self {
        let mut allowed_origins = vec![normalize_origin(page_origin)];
        allowed_origins.extend(extra.iter().map(|origin| normalize_origin(origin)));
        Self { allowed_origins }
    }

    /// Whether a top-level navigation to `url` is allowed: `about:blank`, or a URL on one of
    /// the allowed origins.
    pub fn allows(&self, url: &str) -> bool {
        if url == "about:blank" {
            return true;
        }
        let Some(origin) = origin_of(url) else {
            return false;
        };
        self.allowed_origins.contains(&origin)
    }

    /// [`allows`](Self::allows), logging a navigation it refuses: what every backend's
    /// navigation handler answers.
    pub fn permits(&self, url: &str) -> bool {
        let allowed = self.allows(url);
        if !allowed {
            log::warn!("blocked navigation away from the editor bundle: {url}");
        }
        allowed
    }
}

/// The origin of `url` (`scheme://host[:port]`, lowercased, default ports dropped), as the
/// navigation policy compares them; a URL without a host is compared as written.
pub fn url_origin(url: &str) -> String {
    normalize_origin(url)
}

fn normalize_origin(origin: &str) -> String {
    origin_of(origin).unwrap_or_else(|| origin.trim_end_matches('/').to_ascii_lowercase())
}

/// `scheme://host[:port]`, lowercased. Default ports are dropped.
fn origin_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let scheme = parsed.scheme().to_ascii_lowercase();
    Some(match parsed.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> AssetServer {
        let mut files = HashMap::new();
        files.insert("index.html".to_string(), b"<!doctype html>".to_vec());
        files.insert("assets/app.js".to_string(), b"console.log(1)".to_vec());
        files.insert("assets/dsp.wasm".to_string(), vec![0, 97, 115, 109]);
        AssetServer::new(
            AssetSource::Memory(files),
            &ContentSecurityPolicy {
                allowed_origins: vec!["https://api.example.com".into()],
                image_origins: Vec::new(),
            },
        )
        .unwrap()
    }

    fn header<'a>(response: &'a AssetResponse, name: &str) -> Option<&'a str> {
        response
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn the_default_policy_is_offline_and_opt_ins_add_exactly_their_origins() {
        let offline = ContentSecurityPolicy {
            allowed_origins: Vec::new(),
            image_origins: Vec::new(),
        }
        .header_value();
        assert!(offline.contains("img-src 'self' data: blob:;"));
        assert!(!offline.contains("https://"));
        let store = ContentSecurityPolicy {
            allowed_origins: vec!["https://api.example.com".into()],
            image_origins: vec!["https://cdn.example.com".into()],
        }
        .header_value();
        assert!(store.contains("img-src 'self' data: blob: https://cdn.example.com;"));
        assert!(store.contains("https://api.example.com"));
        assert!(
            !store.contains("connect-src 'self' https://cdn.example.com"),
            "images don't open fetches"
        );
    }

    #[test]
    fn serves_index_with_csp_and_assets_with_mime_types() {
        let server = server();
        let index = server.respond("GET", "/");
        assert_eq!(index.status, 200);
        assert_eq!(
            header(&index, "content-type"),
            Some("text/html; charset=utf-8")
        );
        let csp = header(&index, "content-security-policy").unwrap();
        assert!(csp.contains("script-src 'self' 'wasm-unsafe-eval'"));
        assert!(csp.contains("https://api.example.com"));
        assert!(csp.contains("nova-signal://localhost"));
        assert!(csp.contains("http://wxp-channel.localhost"));
        assert!(!csp.contains(" 'unsafe-eval'"), "no JavaScript eval");
        assert!(csp.contains("object-src 'none'"));

        let wasm = server.respond("GET", "/assets/dsp.wasm");
        assert_eq!(header(&wasm, "content-type"), Some("application/wasm"));
        assert_eq!(header(&wasm, "x-content-type-options"), Some("nosniff"));
        assert!(header(&wasm, "content-security-policy").is_none());
        assert_eq!(&*wasm.body, &[0, 97, 115, 109]);
    }

    #[test]
    fn rejects_paths_that_leave_the_bundle() {
        let server = server();
        for path in [
            "/../secret",
            "/assets/../../etc/passwd",
            "/%2e%2e/x",
            "/a\\b",
            "/C:/x",
        ] {
            assert_eq!(server.respond("GET", path).status, 400, "{path}");
        }
        assert_eq!(
            normalize_path("/assets/./app.js").as_deref(),
            Some("assets/app.js")
        );
        assert_eq!(normalize_path("/a%20b.js").as_deref(), Some("a b.js"));
    }

    #[test]
    fn missing_files_404_but_routes_fall_back_to_index() {
        let server = server();
        assert_eq!(server.respond("GET", "/missing.js").status, 404);
        let route = server.respond("GET", "/settings");
        assert_eq!(route.status, 200);
        assert_eq!(&*route.body, b"<!doctype html>");
    }

    #[test]
    fn only_safe_methods_are_served() {
        let server = server();
        assert_eq!(server.respond("POST", "/").status, 405);
        assert_eq!(server.respond("OPTIONS", "/").status, 204);
        let head = server.respond("HEAD", "/");
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());
    }

    #[test]
    fn serves_from_a_zip() {
        let bytes = crate::ui_archive::tests::archive(&[
            ("index.html", b"zip index", true),
            ("logo.png", &[1, 2, 3], false),
        ]);
        let bytes: &'static [u8] = Box::leak(bytes.into_boxed_slice());
        let server =
            AssetServer::new(AssetSource::Zip(bytes), &ContentSecurityPolicy::default()).unwrap();
        assert_eq!(&*server.respond("GET", "/index.html").body, b"zip index");
        let logo = server.respond("GET", "/logo.png");
        assert_eq!(header(&logo, "content-type"), Some("image/png"));
        assert_eq!(&*logo.body, &[1, 2, 3]);
        assert!(
            AssetServer::new(
                AssetSource::Zip(b"not a zip"),
                &ContentSecurityPolicy::default()
            )
            .is_err()
        );
    }

    #[test]
    fn navigation_policy_allows_only_bundle_and_listed_origins() {
        let policy = NavigationPolicy::new(
            "nova-plugin://localhost/",
            &["https://docs.example.com".to_string()],
        );
        assert!(policy.allows("nova-plugin://localhost/index.html"));
        assert!(policy.allows("nova-plugin://LOCALHOST/settings"));
        assert!(policy.allows("https://docs.example.com/guide"));
        assert!(policy.allows("about:blank"));
        assert!(!policy.allows("https://evil.example.com/"));
        assert!(!policy.allows("https://docs.example.com:8443/"));
        assert!(!policy.allows("file:///etc/passwd"));
        assert!(!policy.allows("javascript:alert(1)"));

        let dev = NavigationPolicy::new("http://127.0.0.1:5173/", &[]);
        assert!(dev.allows("http://127.0.0.1:5173/src/main.tsx"));
        assert!(!dev.allows("http://127.0.0.1:5174/"));
    }

    #[test]
    fn mime_table_covers_bundle_types() {
        assert_eq!(mime_type("a.mjs"), "text/javascript; charset=utf-8");
        assert_eq!(mime_type("a.WOFF2"), "font/woff2");
        assert_eq!(mime_type("model.glb"), "model/gltf-binary");
        assert_eq!(mime_type("noext"), "application/octet-stream");
    }
}
