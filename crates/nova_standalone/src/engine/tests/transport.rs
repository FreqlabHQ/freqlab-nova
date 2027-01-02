//! The transport as the plugin sees it through the engine: blocks split at the loop's end,
//! and the steady and system clocks on every block.

use super::*;
use nova_plugin_api::TransportEvent;

/// Each block's length and the transport it was given.
type Blocks = Arc<Mutex<Vec<(u32, TransportEvent)>>>;

/// Records [`Blocks`].
struct Recorder(Blocks);

impl ActiveProcessor for Recorder {
    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any + Send> {
        self
    }

    fn process(&mut self, context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
        if let Some(transport) = context.transport {
            self.0
                .lock()
                .unwrap()
                .push((context.frames_count, transport));
        }
        Ok(ProcessStatus::Continue)
    }

    fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
        Ok(())
    }
}

fn recording_rig(period: u32) -> (Rig, Blocks) {
    let mut rig = rig(vec![2], vec![2], period);
    rig.engine.take_processor().unwrap();
    let blocks = Arc::new(Mutex::new(Vec::new()));
    rig.shared
        .processor
        .swap(Some(Box::new(Box::new(Recorder(blocks.clone())))));
    (rig, blocks)
}

#[test]
fn a_looping_transport_ends_a_block_at_the_loop_end_and_starts_the_next_at_its_start() {
    let (mut rig, blocks) = recording_rig(480);
    // A half-beat loop, the play head 100 frames (at 120 bpm and 48 kHz) before its end.
    rig.engine.transport.set_loop_region(0.0, 0.5);
    rig.engine.transport.set_looping(true);
    rig.engine.transport.jump(0.5 - 100.0 / 24_000.0);
    run(&mut rig.engine, &[], 2, 480, 1_000_000);
    let blocks = blocks.lock().unwrap();
    let lengths: Vec<u32> = blocks.iter().map(|(frames, _)| *frames).collect();
    assert_eq!(lengths, vec![100, 380]);
    assert!(blocks[0].1.flags.is_loop_active());
    assert_eq!(blocks[1].1.song_position_beats, 0.0);
    // The second part's clocks are 100 frames on.
    assert_eq!(blocks[1].1.steady_time, Some(100));
    assert_eq!(
        blocks[1].1.system_time_ns,
        Some(1_000_000 + frames_to_ns(100, 48_000.0))
    );
}

#[test]
fn the_steady_clock_runs_on_across_streams_and_whatever_the_play_head_does() {
    let (mut rig, blocks) = recording_rig(64);
    rig.engine.transport.set_playing(false);
    run(&mut rig.engine, &[], 2, 64, 0);
    rig.engine.transport.rewind();
    run(&mut rig.engine, &[], 2, 64, 1_000_000);
    rig.restart(64);
    run(&mut rig.engine, &[], 2, 64, 2_000_000);
    let steady: Vec<Option<i64>> = blocks
        .lock()
        .unwrap()
        .iter()
        .map(|(_, transport)| transport.steady_time)
        .collect();
    assert_eq!(steady, vec![Some(0), Some(64), Some(128)]);
}
