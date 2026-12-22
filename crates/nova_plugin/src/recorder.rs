//! Debug builds only: `nova record` support. A thread per instance looks for a request
//! file every half second; the first instance of the plugin to claim it records its
//! signals and parameter changes for the requested time and writes a browser-mode
//! recording.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use base64::Engine as _;
use nova_signal::{OfflineAnalysis, encode_batch, record_request_dir, record_request_file};
use serde::Deserialize;

use crate::offline::{RecordedFrame, RecordedParam, RecordedSignal, Recording};
use crate::shared::Shared;

const POLL: Duration = Duration::from_millis(500);
const TICK: Duration = Duration::from_millis(16);
/// Longest recording a request may ask for.
const MAX_SECONDS: f64 = 600.0;

#[derive(Deserialize)]
struct Request {
    out: PathBuf,
    seconds: f64,
}

/// Starts the watcher once per instance.
pub(crate) fn start(shared: &Arc<Shared>) {
    if shared.recorder_started.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(dir) = record_request_dir() else {
        return;
    };
    let weak = Arc::downgrade(shared);
    let live = crate::data::LIVE_THREADS.enter();
    if let Err(error) = std::thread::Builder::new()
        .name("nova-record".into())
        .spawn(move || {
            let _live = live;
            watch(weak, dir);
        })
    {
        log::warn!("nova record: could not start the request watcher: {error}");
    }
}

fn watch(weak: Weak<Shared>, dir: PathBuf) {
    let instance = format!("{}-{:p}", std::process::id(), weak.as_ptr());
    // Until the instance is gone or the library is about to be unloaded.
    while !crate::data::LIVE_THREADS.pause(POLL) {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let request = record_request_file(&dir, shared.info.id);
        if !request.exists() {
            continue;
        }
        // Claim it: rename is atomic, so one instance wins.
        let claimed = dir.join(format!("{}.{instance}.claimed", shared.info.id));
        if std::fs::rename(&request, &claimed).is_err() {
            continue;
        }
        let parsed = std::fs::read_to_string(&claimed)
            .ok()
            .and_then(|text| serde_json::from_str::<Request>(&text).ok());
        if let Some(request) = parsed {
            record(shared, &weak, &request);
        } else {
            log::warn!("nova record: unreadable request {}", claimed.display());
        }
        let _ = std::fs::remove_file(&claimed);
    }
}

/// Records until the time is up or the instance goes away; writes whatever it has.
fn record(shared: Arc<Shared>, weak: &Weak<Shared>, request: &Request) {
    let info = shared.info;
    let sample_rate = shared.active.sample_rate();
    let mut analysis = OfflineAnalysis::new(
        shared.sources.clone(),
        crate::info::signal_specs(info.signals, &shared.sources),
    );
    let started = Instant::now();
    let length = Duration::from_secs_f64(request.seconds.clamp(0.1, MAX_SECONDS));
    let mut last: Vec<f64> = (0..info.params.len())
        .map(|index| shared.params.get_at(index))
        .collect();
    // Starting values first, so a replay begins with the recorded settings.
    let mut params: Vec<RecordedParam> = info
        .params
        .iter()
        .zip(&last)
        .map(|(spec, value)| RecordedParam {
            t: 0.0,
            key: spec.key.to_string(),
            value: *value,
        })
        .collect();
    let mut frames = Vec::new();
    let mut batch = Vec::new();
    drop(shared);
    log::info!("nova record: {} for {:?}", info.id, length);
    while started.elapsed() < length && !crate::data::LIVE_THREADS.pause(TICK) {
        let Some(shared) = weak.upgrade() else {
            break;
        };
        let t = started.elapsed().as_secs_f64() * 1000.0;
        for (index, previous) in last.iter_mut().enumerate() {
            let value = shared.params.get_at(index);
            if value != *previous {
                *previous = value;
                params.push(RecordedParam {
                    t,
                    key: info.params[index].key.to_string(),
                    value,
                });
            }
        }
        let ready = analysis.tick();
        if !ready.is_empty() {
            batch.clear();
            encode_batch(&ready, &mut batch);
            frames.push(RecordedFrame {
                t,
                b: base64::engine::general_purpose::STANDARD.encode(&batch),
            });
        }
    }
    let recording = Recording {
        format: "nova-recording",
        version: 1,
        plugin: info.id.to_string(),
        sample_rate,
        signals: analysis
            .specs()
            .iter()
            .map(|spec| RecordedSignal {
                key: spec.key.clone(),
                id: spec.id,
                kind: spec.kind,
                size: spec.size,
            })
            .collect(),
        frames,
        params,
        duration_ms: started.elapsed().as_secs_f64() * 1000.0,
    };
    // Replaced whole, so the CLI never reads half a file.
    let written = serde_json::to_vec(&recording)
        .map_err(std::io::Error::other)
        .and_then(|bytes| nova_files::write_atomically(&request.out, &bytes));
    match written {
        Ok(()) => log::info!("nova record: wrote {}", request.out.display()),
        Err(error) => log::warn!("nova record: {}: {error}", request.out.display()),
    }
}
