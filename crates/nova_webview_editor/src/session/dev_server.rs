//! The debug-build path: probing the UI dev server and the page shown while it isn't up.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use nova_webview::escape_html;
use url::{Host, Url};

pub(super) enum ProbeOutcome {
    Reachable,
    Skipped,
}

#[derive(Debug)]
pub(super) struct UrlProbeError {
    /// The endpoint that was tried, for the fallback page.
    pub(super) target: String,
    /// The system's own words for the failure: the reader is a developer.
    pub(super) error: String,
}

#[derive(Debug)]
pub(super) struct ProbeTarget {
    /// Resolved ahead of the probe, so opening the editor never waits on DNS.
    pub(super) addresses: Vec<SocketAddr>,
    /// The endpoint as the log and the fallback page show it.
    pub(super) display: String,
}

/// Whether anything listens at `url`: one TCP connection, no HTTP request, no TLS, no
/// status code. It exists to catch the blank editor of a dev server that isn't running
/// or can't be reached.
pub(super) fn probe_frontend_url(
    url: &str,
    timeout: Duration,
) -> Result<ProbeOutcome, UrlProbeError> {
    let parsed = Url::parse(url).map_err(|error| UrlProbeError {
        target: url.to_string(),
        error: format!("URL parse failed: {error}"),
    })?;

    // Custom schemes are answered inside the WebView (the bundle's assets come from
    // `ASSET_SCHEME`), so there is no server to probe.
    if !matches!(parsed.scheme(), "http" | "https") {
        return Ok(ProbeOutcome::Skipped);
    }

    let Some(target) = probe_target(&parsed)? else {
        return Ok(ProbeOutcome::Skipped);
    };

    if target.addresses.is_empty() {
        return Err(UrlProbeError {
            target: target.display,
            error: "probe target produced no socket addresses".to_string(),
        });
    }

    // Embedded WebViews don't reliably show their own network error pages in plugin hosts:
    // probing first makes a refused or unreachable URL visible instead of blank.
    let mut errors = Vec::new();
    let started_at = Instant::now();
    for address in target.addresses {
        let elapsed = started_at.elapsed();
        if elapsed >= timeout {
            errors.push(format!("{address}: probe timeout elapsed"));
            break;
        }

        let remaining = timeout.saturating_sub(elapsed);
        match TcpStream::connect_timeout(&address, remaining) {
            Ok(_) => return Ok(ProbeOutcome::Reachable),
            Err(error) => errors.push(format!("{address}: {error}")),
        }
    }

    Err(UrlProbeError {
        target: target.display,
        error: errors.join("; "),
    })
}

/// Converts a URL into TCP endpoints that are safe to probe synchronously.
///
/// Other domain names are skipped: std's DNS resolution has no timeout, and this runs while
/// the host creates the GUI. `localhost` is mapped by hand, so the usual dev-server URLs still
/// get the fallback page without touching DNS.
pub(super) fn probe_target(url: &Url) -> Result<Option<ProbeTarget>, UrlProbeError> {
    let host = url.host().ok_or_else(|| UrlProbeError {
        target: url.as_str().to_string(),
        error: "URL has no host".to_string(),
    })?;
    let port = url.port_or_known_default().ok_or_else(|| UrlProbeError {
        target: url.as_str().to_string(),
        error: format!("URL scheme has no known default port: {}", url.scheme()),
    })?;

    let (addresses, display_host) = match host {
        Host::Domain(domain) if domain.eq_ignore_ascii_case("localhost") => (
            vec![
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
                SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
            ],
            domain.to_string(),
        ),
        Host::Domain(_) => return Ok(None),
        Host::Ipv4(address) => (
            vec![SocketAddr::new(IpAddr::V4(address), port)],
            address.to_string(),
        ),
        Host::Ipv6(address) => {
            let display = format!("[{address}]");
            (vec![SocketAddr::new(IpAddr::V6(address), port)], display)
        }
    };

    let display = format!("{display_host}:{port}");
    Ok(Some(ProbeTarget { addresses, display }))
}

/// How often the waiting page checks whether the dev server has started.
const DEV_SERVER_RETRY_MS: u64 = 1_000;

/// The page a debug build shows while its UI dev server isn't running: in the plugin's
/// `ui.background` colour, saying how to start the server, retrying every second and
/// switching to the editor as soon as the server answers. The raw connection error is kept,
/// smaller, because it tells "not running" from a wrong port or a firewall.
pub(super) fn dev_server_waiting_html(
    url: &str,
    error: &UrlProbeError,
    product: &str,
    background: Option<(u8, u8, u8)>,
) -> String {
    let (red, green, blue) = background.unwrap_or(nova_webview::DEFAULT_BACKGROUND);
    // Rec. 709 luma decides between light and dark text.
    let luma = 0.2126 * f64::from(red) + 0.7152 * f64::from(green) + 0.0722 * f64::from(blue);
    let (text, muted, panel) = if luma > 140.0 {
        ("#16171d", "#55586a", "rgba(0,0,0,0.06)")
    } else {
        ("#e6e7ee", "#9a9db0", "rgba(255,255,255,0.06)")
    };
    let background = format!("#{red:02x}{green:02x}{blue:02x}");
    let product_html = escape_html(product);
    let url_html = escape_html(url);
    let target_html = escape_html(&error.target);
    let error_html = escape_html(&error.error);
    let url_js = escape_js_string(url);

    // Dependency-free: it's what shows when the real editor can't be fetched.
    format!(
        r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <title>{product_html}: waiting for the UI dev server</title>
    <style>
      :root {{ font: 13px/1.5 -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif; }}
      html, body {{ margin: 0; height: 100%; background: {background}; color: {text}; }}
      body {{ display: grid; place-items: center; }}
      main {{ box-sizing: border-box; width: min(560px, 100vw); padding: 24px; }}
      h1 {{ margin: 0 0 4px; font-size: 16px; font-weight: 600; }}
      p {{ margin: 0 0 14px; color: {muted}; }}
      code, pre {{ font: 12px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; }}
      pre {{ margin: 0 0 14px; padding: 10px 12px; border-radius: 6px; background: {panel}; color: {text}; white-space: pre-wrap; overflow-wrap: anywhere; }}
      #status {{ display: flex; align-items: center; gap: 8px; color: {muted}; }}
      #status::before {{ content: ""; width: 8px; height: 8px; border-radius: 50%; background: currentColor; animation: pulse 1.2s ease-in-out infinite; }}
      @keyframes pulse {{ 50% {{ opacity: 0.25; }} }}
      @media (prefers-reduced-motion: reduce) {{ #status::before {{ animation: none; }} }}
      details {{ margin-top: 18px; color: {muted}; font-size: 12px; }}
      summary {{ cursor: pointer; }}
    </style>
  </head>
  <body>
    <main>
      <h1>{product_html} is a debug build</h1>
      <p>Its editor loads from the UI dev server at <code>{url_html}</code>, which isn't running.
        Start it from the project folder:</p>
      <pre>nova dev</pre>
      <p>The editor appears here as soon as the server answers. To use another address, set
        <code>NOVA_DEV_URL</code> before starting the host. Release builds embed the editor and
        need no server.</p>
      <div id="status" role="status">Waiting for {target_html}…</div>
      <details>
        <summary>Connection error</summary>
        <pre id="error">{error_html}</pre>
      </details>
    </main>
    <script>
      const url = "{url_js}";
      const status = document.getElementById("status");
      async function check() {{
        const controller = new AbortController();
        const timer = setTimeout(() => controller.abort(), {DEV_SERVER_RETRY_MS});
        try {{
          await fetch(url, {{ method: "GET", mode: "no-cors", cache: "no-store", signal: controller.signal }});
          status.textContent = "Dev server found, loading the editor…";
          window.location.replace(url);
          return;
        }} catch (_) {{
          // Not up yet; try again.
        }} finally {{
          clearTimeout(timer);
        }}
        setTimeout(check, {DEV_SERVER_RETRY_MS});
      }}
      setTimeout(check, {DEV_SERVER_RETRY_MS});
    </script>
  </body>
</html>"#
    )
}

fn escape_js_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '&' => escaped.push_str("\\x26"),
            '<' => escaped.push_str("\\x3C"),
            '>' => escaped.push_str("\\x3E"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            '\u{2028}' => escaped.push_str("\\u2028"),
            '\u{2029}' => escaped.push_str("\\u2029"),
            _ => escaped.push(character),
        }
    }
    escaped
}
