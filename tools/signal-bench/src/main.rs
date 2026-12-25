//! nova-signal-bench: measures signal transports in the platform WebView.
//!
//! Opens `--editors` windows, each with one WebView, and sends one batch of about
//! `--bytes` bytes to every WebView at 60 Hz through a nova_signal transport, until each
//! page has received `--frames` batches. Prints one JSON object with the page-side
//! latency and decode times and the native call times.
//!
//! The send time travels in each frame's `sample_position` field (microseconds since the
//! Unix epoch), so latency is measured from just before the native call to after decode.
//!
//! Usage: nova-signal-bench --encoding base64 --bytes 8192 --editors 1 --frames 720

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a command-line tool: the terminal is its output"
)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nova_signal::transport::FETCH_SCHEME;
use nova_signal::{
    FetchStore, ScriptSink, SignalEncoding, SignalFrame, SignalKind, encode_batch, fnv1a_32,
    make_transport,
};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_TYPE};
use wry::http::{HeaderValue, Response};
use wry::{Rect, WebViewBuilder};

const TICK: Duration = Duration::from_micros(16_667);
const TIMEOUT: Duration = Duration::from_secs(120);
/// Floats per frame: a 512-bin spectrum.
const VALUES_PER_FRAME: usize = 512;
/// Clock calibration pings per WebView before frames are sent.
const PINGS: usize = 40;

struct Args {
    encoding: SignalEncoding,
    bytes: usize,
    editors: usize,
    frames: usize,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        encoding: SignalEncoding::Base64,
        bytes: 8192,
        editors: 1,
        frames: 720,
    };
    let mut iter = std::env::args().skip(1);
    while let Some(flag) = iter.next() {
        let value = iter.next().ok_or(format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--encoding" => {
                args.encoding =
                    SignalEncoding::parse(&value).ok_or(format!("unknown encoding {value}"))?
            }
            "--bytes" => args.bytes = value.parse().map_err(|e| format!("--bytes: {e}"))?,
            "--editors" => args.editors = value.parse().map_err(|e| format!("--editors: {e}"))?,
            "--frames" => args.frames = value.parse().map_err(|e| format!("--frames: {e}"))?,
            other => return Err(format!("unknown flag {other}")),
        }
    }
    Ok(args)
}

/// Frames whose encoded batch is about `bytes` long, split into 512-value signals the
/// way several real signals would share one tick.
fn make_frames(bytes: usize) -> Vec<SignalFrame> {
    let mut values = bytes.saturating_sub(8) / 4;
    let mut frames = Vec::new();
    let mut index = 0;
    while values > 8 {
        let header_values = 32 / 4;
        let count = (values - header_values).min(VALUES_PER_FRAME);
        let data = (0..count)
            .map(|i| ((i as f32) * 0.0137).sin() * 0.73)
            .collect();
        frames.push(SignalFrame {
            signal_id: fnv1a_32(&format!("bench.{index}")),
            kind: SignalKind::Fft,
            sequence: 0,
            sample_rate: 48_000.0,
            sample_position: 0,
            data,
        });
        values -= count + header_values;
        index += 1;
    }
    frames
}

struct WebViewSink(Rc<wry::WebView>);

impl ScriptSink for WebViewSink {
    fn eval(&self, script: String) -> Result<(), nova_signal::ScriptError> {
        self.0
            .evaluate_script(&script)
            .map_err(|e| e.to_string().into())
    }
}

fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64)
}

fn percentile(values: &mut [f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    values[((values.len() as f64 * p) as usize).min(values.len() - 1)]
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let html = include_str!("bench.html").replace("__FRAMES__", &args.frames.to_string());
    let event_loop = EventLoopBuilder::new().build();
    let (tx, rx) = mpsc::channel::<String>();

    let mut windows = Vec::new();
    let mut transports = Vec::new();
    for index in 0..args.editors {
        let window = WindowBuilder::new()
            .with_title(format!("nova signal bench {index}"))
            .with_inner_size(LogicalSize::new(320.0, 240.0))
            .build(&event_loop)?;
        let store = FetchStore::new(scheme_base_url(FETCH_SCHEME), 8);
        let html = html.clone();
        let tx = tx.clone();
        let handler_store = store.clone();
        let webview = WebViewBuilder::new()
            .with_bounds(Rect {
                position: tao::dpi::LogicalPosition::new(0.0, 0.0).into(),
                size: LogicalSize::new(320.0, 240.0).into(),
            })
            .with_custom_protocol("nova-bench".into(), move |_, _| {
                let mut response = Response::new(html.clone().into_bytes().into());
                response.headers_mut().insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                );
                response
            })
            .with_custom_protocol(FETCH_SCHEME.into(), move |_, request| {
                let body = handler_store
                    .take_path(request.uri().path())
                    .unwrap_or_default();
                let mut response = Response::new(body.into());
                let headers = response.headers_mut();
                headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
                headers.insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
                response
            })
            .with_url(if cfg!(windows) {
                "http://nova-bench.localhost/"
            } else {
                "nova-bench://localhost/"
            })
            .with_ipc_handler(move |message| {
                // Timestamp on arrival, not when the tick drains the channel.
                let _ = tx.send(format!("{index}|{}|{}", now_micros(), message.body()));
            })
            .build_as_child(&window)?;
        let webview = Rc::new(webview);
        transports.push(make_transport(
            args.encoding,
            WebViewSink(webview.clone()),
            Some(store),
        )?);
        windows.push((window, webview));
    }

    let template = make_frames(args.bytes);
    let mut batch = Vec::new();
    encode_batch(&template, &mut batch);
    let batch_bytes = batch.len();

    let native_us = Rc::new(RefCell::new(Vec::<f64>::new()));
    let mut ready = 0;
    // Per WebView: pongs received and the offset from the lowest round trip so far.
    let mut calibration = vec![(0usize, u64::MAX, 0i64); args.editors];
    let mut calibrated = false;
    let mut results: Vec<serde_json::Value> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut sequence = 0u64;
    let mut frames = template;
    let started = Instant::now();
    let encoding = args.encoding;
    let editors = args.editors;
    let mut next_tick = Instant::now() + TICK;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(next_tick);
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *control_flow = ControlFlow::Exit,
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                next_tick += TICK;
                *control_flow = ControlFlow::WaitUntil(next_tick);
                while let Ok(tagged) = rx.try_recv() {
                    let mut parts = tagged.splitn(3, '|');
                    let index: usize = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                    let arrived: i64 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                    let message = parts.next().unwrap_or("");
                    let value: Option<serde_json::Value> = serde_json::from_str(message).ok();
                    if let Some(value) = &value
                        && let Some(pong) = value.get("pong")
                    {
                        let received_at = arrived;
                        let sent_at = pong.as_i64().unwrap_or(0);
                        let page = value["page"].as_f64().unwrap_or(0.0) as i64;
                        let rtt = (received_at - sent_at).max(0) as u64;
                        let entry = &mut calibration[index];
                        entry.0 += 1;
                        if rtt < entry.1 {
                            entry.1 = rtt;
                            entry.2 = page - (sent_at + rtt as i64 / 2);
                        }
                    } else if message == "ready" {
                        ready += 1;
                    } else if message.contains("\"error\"") {
                        errors.push(message.to_string());
                    } else if let Some(value) = value {
                        results.push(value);
                    }
                }
                let timed_out = started.elapsed() > TIMEOUT;
                if results.len() >= editors || !errors.is_empty() || timed_out {
                    let mut native = native_us.borrow().clone();
                    let summary = serde_json::json!({
                        "encoding": encoding.as_str(),
                        "batchBytes": batch_bytes,
                        "editors": editors,
                        "pages": results,
                        "errors": errors,
                        "timedOut": timed_out,
                        "nativeCallMicrosP50": percentile(&mut native, 0.5),
                        "nativeCallMicrosP99": percentile(&mut native, 0.99),
                        "calibrationRttMicros": calibration.iter().map(|c| c.1).collect::<Vec<_>>(),
                        "pid": std::process::id(),
                    });
                    println!("{summary}");
                    *control_flow = ControlFlow::Exit;
                    return;
                }
                if ready < editors {
                    return;
                }
                if !calibrated {
                    // A script that doesn't run ends the run with its error rather than
                    // waiting out the timeout for a page that never calibrates.
                    if calibration.iter().all(|c| c.0 >= PINGS) {
                        for ((_, webview), entry) in windows.iter().zip(&calibration) {
                            if let Err(error) = webview
                                .evaluate_script(&format!("window.__novaClockOffset({})", entry.2))
                            {
                                errors.push(error.to_string());
                            }
                        }
                        calibrated = true;
                    } else {
                        for (_, webview) in &windows {
                            if let Err(error) = webview
                                .evaluate_script(&format!("window.__novaPing({})", now_micros()))
                            {
                                errors.push(error.to_string());
                            }
                        }
                    }
                    return;
                }
                sequence += 1;
                for transport in &transports {
                    let sent_at = now_micros();
                    for frame in &mut frames {
                        frame.sequence = sequence;
                        frame.sample_position = sent_at;
                    }
                    let call_started = Instant::now();
                    encode_batch(&frames, &mut batch);
                    if let Err(error) = transport.send(&batch) {
                        errors.push(error.to_string());
                    }
                    native_us
                        .borrow_mut()
                        .push(call_started.elapsed().as_secs_f64() * 1e6);
                }
            }
            _ => {}
        }
    });
}

/// How a page reaches custom scheme `scheme`: wry maps it to `http://<scheme>.localhost` on
/// Windows and keeps `<scheme>://localhost` elsewhere (the same rule as
/// `wxp::custom_scheme_origin`, which the bench doesn't depend on).
fn scheme_base_url(scheme: &str) -> String {
    if cfg!(windows) {
        format!("http://{scheme}.localhost/")
    } else {
        format!("{scheme}://localhost/")
    }
}
