//! Disk streaming with read-ahead: a worker thread decodes a file into a ring buffer ahead
//! of playback, and the audio thread reads the ring without locking, allocating or
//! touching the disk, looping the file or a range of it if asked.
//!
//! A [`StreamingReader`] is also a [`Source`] (and [`Positionable`]), so it feeds the same
//! chains a file loaded into memory does: a `ResamplingSource` to play it at the session's
//! rate, a `ProcessorSource`, a `MixerSource`.

use crate::error::AudioIoError;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use nova_dsp::source::{Output, Positionable, Source};
use nova_sync::{AudioConsumer, AudioProducer, audio_ring};

use crate::{AudioStream, MAX_CHANNELS};

/// No seek waiting for the worker.
const NO_SEEK: u64 = u64::MAX;
/// Frames the worker decodes at a time.
const CHUNK: usize = 1024;
/// How long the worker sleeps when the ring is full (or the file has ended).
const IDLE: Duration = Duration::from_millis(2);

/// A file streamed from disk by a background thread. [`read`](Self::read) and
/// [`seek`](Self::seek) are real-time safe: call them from `process`. Opening, dropping
/// and [`error`](Self::error) aren't (they start and join the thread, or lock).
///
/// After a seek, reads return silence until the worker has refilled the ring from the new
/// place (usually a few milliseconds); a sampler that needs the start of every note at
/// once keeps that start in memory and streams the rest from a seek past it. A read the
/// worker hasn't kept up with also returns silence for what's missing, and counts an
/// [underrun](Self::underruns).
pub struct StreamingReader {
    inner: Arc<Inner>,
    /// What the worker decoded ahead.
    ring: AudioConsumer,
    worker: Option<JoinHandle<()>>,
    channels: usize,
    sample_rate: u32,
    frames: Option<u64>,
    /// The frame the next read returns (consumer-owned).
    position: u64,
    /// The seek this reader is waiting for the worker to finish, or the last one done.
    generation: u64,
    /// One block per file channel for [`Source::render`], sized by [`Source::prepare`].
    scratch: Vec<Vec<f32>>,
}

/// A seek, between the reader and the worker.
///
/// Each seek is a generation. The reader announces it, drops what the ring holds,
/// stores the frame and requests it, and from then on reads silence until the worker
/// reports that generation ready. The worker stops decoding ahead once a seek is
/// announced, so at most the chunk it was pushing lands after the reader emptied the ring.
/// When it serves the request it seeks the file, records in `fresh_from` how many frames
/// it has pushed so far (everything before that is from before the seek), pushes the
/// first chunk from the new place and reports ready. The reader then skips to
/// `fresh_from` before it takes anything.
///
/// The ring has a chunk more room than the frames kept ahead, for that one late chunk:
/// the first chunk after a seek always fits, without the reader having to read first.
struct Inner {
    /// The frame the newest seek asked for (`NO_SEEK` before any). The worker reads it
    /// for each generation it serves, so a seek can't be taken by an older one.
    seek_to: AtomicU64,
    /// The newest seek the reader is about to request, the newest it requested, and the
    /// newest the worker finished.
    announced: AtomicU64,
    requested: AtomicU64,
    ready: AtomicU64,
    /// Frames the worker had pushed when it started on the newest seek it served.
    fresh_from: AtomicU64,
    /// The worker reached the end of the file (for the current generation).
    ended: AtomicBool,
    stop: AtomicBool,
    underruns: AtomicU64,
    error: std::sync::Mutex<Option<Arc<AudioIoError>>>,
    /// Looping: the worker wraps from `loop_end` (`NO_END`: the file's end) back to
    /// `loop_start`.
    looping: AtomicBool,
    loop_start: AtomicU64,
    loop_end: AtomicU64,
}

/// `loop_end` when the loop runs to the end of the file.
const NO_END: u64 = u64::MAX;

impl StreamingReader {
    /// Opens `path` and starts a worker that keeps up to `buffer_frames` decoded ahead
    /// (a second or two at the session rate is plenty for local disks). Main thread:
    /// opens the file, allocates the ring and spawns a thread.
    ///
    /// # Errors
    ///
    /// As [`AudioStream::open`], and [`ErrorKind::Thread`](crate::ErrorKind::Thread) when
    /// the worker thread can't be spawned.
    pub fn open(path: impl AsRef<Path>, buffer_frames: usize) -> Result<Self, AudioIoError> {
        let stream = AudioStream::open(path)?;
        let channels = stream.channel_count().clamp(1, MAX_CHANNELS);
        let ahead = buffer_frames.max(CHUNK * 2);
        let (producer, ring) = audio_ring(ahead + CHUNK, channels);
        let inner = Arc::new(Inner {
            seek_to: AtomicU64::new(NO_SEEK),
            // Generation 1 is the start of the file: reads wait for the first fill.
            announced: AtomicU64::new(1),
            requested: AtomicU64::new(1),
            ready: AtomicU64::new(0),
            fresh_from: AtomicU64::new(0),
            ended: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
            error: std::sync::Mutex::new(None),
            looping: AtomicBool::new(false),
            loop_start: AtomicU64::new(0),
            loop_end: AtomicU64::new(NO_END),
        });
        let (sample_rate, frames) = (stream.sample_rate(), stream.frames());
        let worker_inner = inner.clone();
        let worker = std::thread::Builder::new()
            .name("nova-stream".into())
            .spawn(move || fill(stream, producer, ahead, &worker_inner))
            .map_err(|error| {
                AudioIoError::thread(format!("can't start the streaming thread: {error}"))
            })?;
        Ok(Self {
            inner,
            ring,
            worker: Some(worker),
            channels,
            sample_rate,
            frames,
            position: 0,
            generation: 1,
            scratch: Vec::new(),
        })
    }

    /// Channels delivered: the file's, clamped to 1..=[`MAX_CHANNELS`].
    pub fn channel_count(&self) -> usize {
        self.channels
    }

    /// The file's sample rate in Hz (no resampling is done).
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Frames in the file, if its header says.
    pub fn frames(&self) -> Option<u64> {
        self.frames
    }

    /// The frame the next [`read`](Self::read) returns.
    pub fn position(&self) -> u64 {
        self.position
    }

    /// Frames decoded and waiting: 0 right after a seek, until the worker catches up.
    /// `[audio-thread]`
    pub fn buffered(&self) -> usize {
        if !self.is_ready() {
            return 0;
        }
        self.ring
            .readable_from(self.inner.fresh_from.load(Ordering::Relaxed))
    }

    /// True once every frame of the file has been read. `[audio-thread]`
    pub fn is_finished(&self) -> bool {
        // `ended` first: once it's seen, the final `tail` is too.
        self.is_ready() && self.inner.ended.load(Ordering::Acquire) && self.buffered() == 0
    }

    /// Reads the next frames into `out` (one buffer per channel, as many frames as the
    /// shortest holds) and returns how many came from the file. The rest is silence:
    /// past the end, while a seek refills, or when the worker fell behind (an underrun).
    /// Buffers past the file's channels are silent. `[audio-thread]`
    pub fn read<C: AsMut<[f32]>>(&mut self, out: &mut [C]) -> usize {
        let wanted = out
            .iter_mut()
            .map(|channel| channel.as_mut().len())
            .min()
            .unwrap_or(0);
        let inner = &*self.inner;
        let mut count = 0;
        if self.is_ready() {
            // `ended` before the ring: a short read after seeing it is the end of the file.
            let ended = inner.ended.load(Ordering::Acquire);
            // A chunk from before the seek may have landed after the seek emptied the ring.
            self.ring.skip_to(inner.fresh_from.load(Ordering::Relaxed));
            count = self.ring.pop(out, wanted);
            for (index, channel) in out.iter_mut().enumerate() {
                let from = if index < self.channels { count } else { 0 };
                channel.as_mut()[from..wanted].fill(0.0);
            }
            if count < wanted && !ended {
                inner.underruns.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            for channel in out.iter_mut() {
                channel.as_mut()[..wanted].fill(0.0);
            }
        }
        self.position += count as u64;
        if let Some((start, end)) = self.known_loop()
            && self.position >= end
            && self.position >= start
        {
            self.position = start + (self.position - start) % (end - start);
        }
        count
    }

    /// Plays `start..end` (`None`: to the end of the file) over and over once
    /// [`set_looping`](Self::set_looping) is on. The worker wraps as it decodes, so a
    /// change reaches frames not yet decoded: up to the buffer's length later. A range
    /// with `end <= start` doesn't loop. `[audio-thread]`
    pub fn set_loop_range(&mut self, start: u64, end: Option<u64>) {
        self.inner.loop_start.store(start, Ordering::Relaxed);
        self.inner
            .loop_end
            .store(end.unwrap_or(NO_END), Ordering::Relaxed);
    }

    /// Turns looping on or off; off, reads end at the file's end. Like a new range, it
    /// reaches frames not yet decoded, and the worker starts decoding at
    /// [`open`](Self::open): to loop from the first frame, set the loop and
    /// [`seek`](Self::seek)`(0)`. Turning it on after the end was reached doesn't restart:
    /// seek. `[audio-thread]`
    pub fn set_looping(&mut self, looping: bool) {
        self.inner.looping.store(looping, Ordering::Relaxed);
    }

    /// Whether looping is on. `[audio-thread]`
    pub fn is_looping(&self) -> bool {
        self.inner.looping.load(Ordering::Relaxed)
    }

    /// The loop as `(start, end)` when looping and its end is known (an explicit end,
    /// or the file's length).
    fn known_loop(&self) -> Option<(u64, u64)> {
        if !self.is_looping() {
            return None;
        }
        let start = self.inner.loop_start.load(Ordering::Relaxed);
        let end = match self.inner.loop_end.load(Ordering::Relaxed) {
            NO_END => self.frames?,
            end => self.frames.map_or(end, |frames| end.min(frames)),
        };
        (end > start).then_some((start, end))
    }

    /// Jumps to `frame`; reads are silent until the worker has refilled from there.
    /// `[audio-thread]`
    pub fn seek(&mut self, frame: u64) {
        self.generation += 1;
        self.position = frame;
        self.inner
            .announced
            .store(self.generation, Ordering::Release);
        self.ring.skip_to(u64::MAX);
        self.inner
            .seek_to
            .store(frame.min(NO_SEEK - 1), Ordering::Relaxed);
        self.inner
            .requested
            .store(self.generation, Ordering::Release);
    }

    /// Reads that came up short because the worker fell behind (not counting seeks or
    /// the end of the file). `[audio-thread]`
    pub fn underruns(&self) -> u64 {
        self.inner.underruns.load(Ordering::Relaxed)
    }

    /// The decode error that stopped the stream, if one did (it then reads as ended).
    /// Locks: not for the audio thread.
    pub fn error(&self) -> Option<Arc<AudioIoError>> {
        self.inner.error.lock().map_or(None, |error| error.clone())
    }

    fn is_ready(&self) -> bool {
        self.inner.ready.load(Ordering::Acquire) == self.generation
    }
}

/// Plays the file as [`read`](StreamingReader::read) does, at the file's own rate: output
/// channel `c` takes file channel `c % channels`, as a `MemorySource` does, so a mono file
/// plays on every channel. Rendering before [`prepare`](Source::prepare) is silent.
impl Source for StreamingReader {
    fn prepare(&mut self, _sample_rate: f64, max_block: usize) {
        // Not `vec![..; n]`: a cloned vector doesn't keep the capacity.
        self.scratch = (0..self.channels)
            .map(|_| Vec::with_capacity(max_block))
            .collect();
    }

    fn render(&mut self, out: &mut Output<'_>) {
        let block = self.scratch.first().map_or(0, Vec::capacity);
        if block == 0 {
            out.clear();
            return;
        }
        let mut done = 0;
        while done < out.len() {
            let frames = (out.len() - done).min(block);
            for channel in &mut self.scratch {
                // Within the capacity `prepare` gave: no allocation.
                channel.resize(frames, 0.0);
            }
            let mut scratch = std::mem::take(&mut self.scratch);
            self.read(&mut scratch);
            self.scratch = scratch;
            let channels = self.scratch.len();
            out.sub_block(done, frames)
                .for_each_channel(|index, target| {
                    target.copy_from_slice(&self.scratch[index % channels]);
                });
            done += frames;
        }
    }
}

impl Positionable for StreamingReader {
    fn position(&self) -> u64 {
        self.position
    }

    /// [`seek`](StreamingReader::seek): silent until the worker has refilled from there.
    fn set_position(&mut self, frame: u64) {
        self.seek(frame);
    }

    fn len(&self) -> Option<u64> {
        self.frames
    }

    fn is_looping(&self) -> bool {
        StreamingReader::is_looping(self)
    }
}

impl Drop for StreamingReader {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl std::fmt::Debug for StreamingReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamingReader")
            .field("channels", &self.channels)
            .field("sample_rate", &self.sample_rate)
            .field("position", &self.position)
            .finish()
    }
}

/// The worker: keeps `ahead` frames decoded in the ring, and serves seeks.
fn fill(mut stream: AudioStream, mut ring: AudioProducer, ahead: usize, inner: &Inner) {
    let mut chunk = vec![vec![0.0_f32; CHUNK]; stream.channel_count().max(1)];
    let mut generation = 0;
    while !inner.stop.load(Ordering::Relaxed) {
        let requested = inner.requested.load(Ordering::Acquire);
        if requested != generation {
            generation = requested;
            let frame = inner.seek_to.load(Ordering::Relaxed);
            let past_end = frame != NO_SEEK && stream.frames().is_some_and(|end| frame >= end);
            let result = if frame == NO_SEEK || past_end {
                Ok(())
            } else {
                stream.seek(frame)
            };
            inner.fresh_from.store(ring.pushed(), Ordering::Relaxed);
            // Past the end: nothing to read, and not an error.
            inner.ended.store(past_end, Ordering::Release);
            if let Err(error) = result {
                fail(inner, error);
            }
            // Fill one chunk before the consumer resumes, if the file has more and no
            // newer seek is on its way (its reader may be emptying the ring).
            if !inner.ended.load(Ordering::Relaxed)
                && inner.announced.load(Ordering::Acquire) == generation
            {
                decode_into(&mut stream, &mut ring, &mut chunk, inner);
            }
            // A newer seek may have arrived meanwhile; then this one is stale.
            if inner.requested.load(Ordering::Acquire) == generation {
                inner.ready.store(generation, Ordering::Release);
            }
            continue;
        }
        let fresh = ring.queued_from(inner.fresh_from.load(Ordering::Relaxed));
        if inner.ended.load(Ordering::Relaxed)
            || inner.announced.load(Ordering::Acquire) != generation
            || fresh + CHUNK > ahead
        {
            std::thread::sleep(IDLE);
            continue;
        }
        decode_into(&mut stream, &mut ring, &mut chunk, inner);
    }
}

/// Decodes up to one chunk and publishes it (the caller checked it fits). When looping,
/// stops at the loop's end and seeks back to its start.
fn decode_into(
    stream: &mut AudioStream,
    ring: &mut AudioProducer,
    chunk: &mut [Vec<f32>],
    inner: &Inner,
) {
    let looping = inner.looping.load(Ordering::Relaxed);
    let start = inner.loop_start.load(Ordering::Relaxed);
    let end = match inner.loop_end.load(Ordering::Relaxed) {
        NO_END => stream.frames(),
        end => Some(stream.frames().map_or(end, |frames| end.min(frames))),
    };
    let looping = looping && end.is_none_or(|end| end > start);
    let want = match end {
        Some(end) if looping => end.saturating_sub(stream.position()).min(CHUNK as u64) as usize,
        _ => CHUNK,
    };
    let frames = if want == 0 {
        0
    } else {
        let mut views: Vec<&mut [f32]> = chunk.iter_mut().map(|c| &mut c[..want]).collect();
        match stream.read(&mut views) {
            Ok(frames) => frames,
            Err(error) => {
                fail(inner, error);
                return;
            }
        }
    };
    ring.push(chunk, frames);
    if looping {
        let at_end = frames < want
            || stream.is_finished()
            || end.is_some_and(|end| stream.position() >= end);
        if !at_end {
            return;
        }
        // Back to the loop's start; a loop that yields nothing (a start past the end of
        // a file of unknown length) ends instead of spinning.
        if frames == 0 && stream.position() == start {
            inner.ended.store(true, Ordering::Release);
        } else if let Err(error) = stream.seek(start) {
            fail(inner, error);
        }
    } else if frames < CHUNK || stream.is_finished() {
        inner.ended.store(true, Ordering::Release);
    }
}

fn fail(inner: &Inner, error: AudioIoError) {
    if let Ok(mut slot) = inner.error.lock() {
        *slot = Some(Arc::new(error));
    }
    inner.ended.store(true, Ordering::Release);
}
