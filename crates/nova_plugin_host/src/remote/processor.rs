//! [`RemoteProcessor`], the audio-thread half of a remote plugin, and what it shares with
//! the main thread.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use nova_graph::{EventBuffer, Node, NodeLayout, ProcessContext, block_chunks};

use super::block::Block;

/// What the main thread and the audio thread share about one activation.
pub(super) struct AudioLink {
    pub(super) block: Block,
    /// The processor still exists (dropping it deactivates the plugin at the next poll).
    pub(super) attached: AtomicBool,
    pub(super) offline: AtomicBool,
    pub(super) hang_timeout: Duration,
    pub(super) deadline: f64,
    /// The block's time shared with the graph's other remote plugins.
    pub(super) budget: Option<Arc<super::BlockBudget>>,
    /// Blocks the helper didn't answer in time.
    pub(super) late: AtomicU32,
    /// Blocks skipped while it caught up or was down.
    pub(super) skipped: AtomicU32,
    /// Parameter events went to the plugin in a block since the last poll (automation):
    /// the state a restart would restore is behind.
    pub(super) automated: AtomicBool,
}

/// A remote plugin's audio-thread half: a graph node whose processing happens in the
/// helper process.
pub struct RemoteProcessor {
    pub(super) link: Arc<AudioLink>,
    pub(super) inputs: u32,
    pub(super) outputs: u32,
    pub(super) latency: u32,
    pub(super) sample_rate: f64,
    pub(super) max_block: usize,
    /// The last block asked for, while the helper hasn't answered it.
    pub(super) last: Option<u32>,
    pub(super) reset: bool,
    pub(super) name: String,
    /// One piece's input events when a block is longer than `max_block`.
    pub(super) chunk_events: EventBuffer,
    /// Prepared for another sample rate than the activation's: outputs silence.
    pub(super) mismatched: bool,
}

/// Polls of the answer word before the audio thread sleeps in the kernel. Each poll also
/// reads the clock, so the spin lasts some tens of microseconds, depending on the machine:
/// longer than a wake costs, far shorter than a block.
const SPINS: u32 = 4_000;

/// Why a block got no answer from the helper.
enum Unanswered {
    /// The helper is down, or still on a block it was late with.
    Skipped,
    /// It didn't finish this block by the deadline.
    Late,
}

impl RemoteProcessor {
    fn silence(context: &mut ProcessContext<'_>, from: usize) {
        let frames = context.frames();
        for output in context.outputs() {
            output[from..frames].fill(0.0);
        }
    }

    /// How long the audio thread waits for a block of `frames` frames.
    fn deadline(&self, frames: usize) -> Duration {
        let link = &*self.link;
        if link.offline.load(Ordering::Relaxed) {
            return link.hang_timeout;
        }
        // A wait no `Duration` holds is as good as the hang timeout: the main thread
        // stops the helper by then.
        let own = Duration::try_from_secs_f64(frames as f64 / self.sample_rate * link.deadline)
            .unwrap_or(link.hang_timeout);
        match link.budget.as_ref().and_then(|budget| budget.remaining()) {
            Some(left) => own.min(left),
            None => own,
        }
    }

    /// Hands the helper the frames `window` of the block and waits for its answer.
    fn exchange(
        &mut self,
        context: &mut ProcessContext<'_>,
        window: Range<usize>,
        split: bool,
    ) -> Result<(), Unanswered> {
        let link = &*self.link;
        let control = link.block.control();
        if control.ready.load(Ordering::Acquire) == 0 {
            self.last = None;
            return Err(Unanswered::Skipped);
        }
        let done = control.done.load(Ordering::Acquire);
        if let Some(last) = self.last {
            if done != last {
                // Still on a block it was late with: don't queue more behind it.
                return Err(Unanswered::Skipped);
            }
            self.last = None;
        }
        let events = if split {
            self.chunk_events
                .assign_window(context.events_in(), window.clone());
            &self.chunk_events
        } else {
            context.events_in()
        };
        let request = control.request.load(Ordering::Relaxed).wrapping_add(1);
        let automated = link.block.write_request(
            window.clone(),
            context.inputs(),
            events,
            context.transport(),
            std::mem::take(&mut self.reset),
        );
        if automated {
            link.automated.store(true, Ordering::Release);
        }
        control.request.store(request, Ordering::SeqCst);
        if control.child_sleeping.load(Ordering::SeqCst) != 0 {
            link.block.signals().request.wake(&control.request);
        }
        let deadline = self.deadline(window.len());
        let started = Instant::now();
        let mut spins = 0;
        loop {
            let done = control.done.load(Ordering::Acquire);
            if done == request {
                break;
            }
            let elapsed = started.elapsed();
            if elapsed >= deadline || control.ready.load(Ordering::Acquire) == 0 {
                self.last = Some(request);
                spend(link, elapsed);
                return Err(Unanswered::Late);
            }
            if spins < SPINS {
                spins += 1;
                std::hint::spin_loop();
                continue;
            }
            control.host_sleeping.store(1, Ordering::SeqCst);
            if control.done.load(Ordering::SeqCst) == done {
                link.block
                    .signals()
                    .done
                    .wait(&control.done, done, deadline - elapsed);
            }
            control.host_sleeping.store(0, Ordering::SeqCst);
        }
        spend(link, started.elapsed());
        let parts = context.parts();
        link.block
            .read_reply(window, parts.outputs, parts.events_out);
        Ok(())
    }
}

/// Takes a wait on the helper off the graph's shared block time, if it has one.
fn spend(link: &AudioLink, waited: Duration) {
    if let Some(budget) = &link.budget {
        budget.spend(waited);
    }
}

impl std::fmt::Debug for RemoteProcessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteProcessor")
            .field("name", &self.name)
            .field("inputs", &self.inputs)
            .field("outputs", &self.outputs)
            .field("latency", &self.latency)
            .field("sample_rate", &self.sample_rate)
            .field("max_block", &self.max_block)
            .field("mismatched", &self.mismatched)
            .finish_non_exhaustive()
    }
}

impl Node for RemoteProcessor {
    fn layout(&self) -> NodeLayout {
        NodeLayout {
            audio_inputs: self.inputs,
            audio_outputs: self.outputs,
            event_input: true,
            event_output: true,
        }
    }

    fn latency(&self) -> u32 {
        self.latency
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn prepare(&mut self, sample_rate: f64, _max_block: usize) {
        // The helper's plugin is activated for one rate; longer blocks are split.
        self.mismatched = sample_rate != self.sample_rate;
    }

    fn reset(&mut self) {
        self.reset = true;
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        if self.mismatched {
            return Self::silence(context, 0);
        }
        let frames = context.frames();
        let split = frames > self.max_block;
        for window in block_chunks(frames, self.max_block) {
            let start = window.start;
            if let Err(unanswered) = self.exchange(context, window, split) {
                // One dropout, however many pieces the block had left.
                let count = match unanswered {
                    Unanswered::Skipped => &self.link.skipped,
                    Unanswered::Late => &self.link.late,
                };
                count.fetch_add(1, Ordering::Relaxed);
                return Self::silence(context, start);
            }
        }
    }
}

impl Drop for RemoteProcessor {
    fn drop(&mut self) {
        self.link.attached.store(false, Ordering::Release);
    }
}
