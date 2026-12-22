//! Model checks of every primitive's orderings. Loom runs each test body under every
//! thread interleaving (up to its preemption bound) and the weak-memory reorderings it
//! models, so these are small: two threads, a handful of operations.
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p nova_sync --test loom --release --target-dir target/loom
//! ```
//!
//! Loom doesn't model every relaxed behaviour (no load buffering, limited fences), so Miri
//! runs the unit tests as well.
#![cfg(loom)]

use loom::sync::Arc;
use loom::thread;
use nova_sync::{
    FrameRing, Handoff, SampleRing, SeqCounter, SpscRing, audio_ring, slot_ring, spsc,
};

/// Waits for `poll` to produce a value, yielding to loom's scheduler meanwhile. Spinning
/// consumers make loom run the other side first and then check the hand-over; a consumer
/// that gives up after one look lets loom skip those schedules.
fn wait_for<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    loop {
        if let Some(value) = poll() {
            return value;
        }
        thread::yield_now();
    }
}

#[test]
fn spsc_ring_hands_values_over_in_order() {
    loom::model(|| {
        // Capacity 1, so the second push waits for the first pop (the slot is reused).
        let ring = Arc::new(SpscRing::<Box<u32>>::new(1));
        let producer = {
            let ring = ring.clone();
            thread::spawn(move || {
                for value in 1..=2 {
                    let mut value = Box::new(value);
                    while let Err(back) = ring.try_push(value) {
                        value = back;
                        thread::yield_now();
                    }
                }
            })
        };
        assert_eq!(*wait_for(|| ring.pop()), 1);
        assert_eq!(*wait_for(|| ring.pop()), 2);
        producer.join().unwrap();
    });
}

#[test]
fn spsc_ring_stays_sound_with_two_producers() {
    loom::model(|| {
        let ring = Arc::new(SpscRing::<u32>::new(2));
        let other = {
            let ring = ring.clone();
            thread::spawn(move || ring.push(1) as usize)
        };
        let mine = ring.push(2) as usize;
        let accepted = mine + other.join().unwrap();
        let mut popped = 0;
        while ring.pop().is_some() {
            popped += 1;
        }
        assert_eq!(popped, accepted);
    });
}

/// A message's bytes are handed over with its header: the consumer never reads a byte the
/// producer is still writing, and the producer never reuses room the consumer is reading.
/// Four bytes of storage and 3-byte messages, so the second message wraps and must wait
/// for the first to be read.
#[test]
fn frame_ring_hands_whole_messages_over() {
    loom::model(|| {
        let ring = Arc::new(FrameRing::<u8>::new(2, 4));
        let producer = {
            let ring = ring.clone();
            thread::spawn(move || {
                for id in 1..=2u8 {
                    while !ring.push(id, &[id; 3]) {
                        thread::yield_now();
                    }
                }
            })
        };
        let mut out = Vec::with_capacity(3);
        for id in 1..=2u8 {
            out.clear();
            let frame = wait_for(|| ring.pop_into(&mut out));
            assert_eq!((frame.header, frame.len, frame.copied), (id, 3, true));
            assert_eq!(out, [id; 3]);
        }
        producer.join().unwrap();
    });
}

#[test]
fn channel_halves_hand_owned_values_over() {
    loom::model(|| {
        let (mut tx, mut rx) = spsc::channel::<Box<u32>>(1);
        let producer = thread::spawn(move || {
            for value in 1..=2 {
                let mut value = Box::new(value);
                while let Err(back) = tx.push(value) {
                    value = back;
                    thread::yield_now();
                }
            }
        });
        assert_eq!(*wait_for(|| rx.pop()), 1);
        assert_eq!(*wait_for(|| rx.pop()), 2);
        producer.join().unwrap();
    });
}

#[test]
fn cached_counters_going_stale_never_lose_or_overwrite_a_value() {
    // Each side works from its copy of the other's counter and rereads only at the full
    // (producer) or empty (consumer) edge. Capacity 2 in 2 slots and 4 values: the
    // producer fills the ring, finds it full by a stale copy, rereads, and wraps onto
    // slots the consumer freed; the consumer drains to empty by its copy and rereads.
    loom::model(|| {
        let (mut tx, mut rx) = spsc::channel::<Box<u32>>(2);
        let producer = thread::spawn(move || {
            for value in 1..=4 {
                let mut value = Box::new(value);
                while let Err(back) = tx.push(value) {
                    value = back;
                    thread::yield_now();
                }
            }
        });
        for expected in 1..=4 {
            assert_eq!(*wait_for(|| rx.pop()), expected);
        }
        producer.join().unwrap();
        assert!(rx.pop().is_none());
    });
}

#[test]
fn slot_ring_publishes_only_finished_packets() {
    loom::model(|| {
        let (mut writer, mut reader) = slot_ring(1, || [0_u32; 2]);
        let thread = thread::spawn(move || {
            for value in 1..=2 {
                while writer
                    .write::<(), ()>(|slot| {
                        *slot = [value, value];
                        Ok(())
                    })
                    .is_err()
                {
                    thread::yield_now();
                }
            }
        });
        assert_eq!(wait_for(|| reader.read(|slot| *slot)), [1, 1]);
        assert_eq!(wait_for(|| reader.read(|slot| *slot)), [2, 2]);
        thread.join().unwrap();
    });
}

#[test]
fn handoff_moves_values_without_leaks_or_double_frees() {
    loom::model(|| {
        let handoff = Arc::new(Handoff::<[u32; 2]>::new());
        let audio = {
            let handoff = handoff.clone();
            thread::spawn(move || {
                let value = wait_for(|| handoff.take());
                assert_eq!(value[0], value[1]);
                if let Err(kept) = handoff.retire(value) {
                    drop(kept);
                }
            })
        };
        handoff.publish(Box::new([1, 1]));
        handoff.publish(Box::new([2, 2]));
        audio.join().unwrap();
        handoff.collect();
        handoff.clear_pending();
    });
}

#[test]
fn seq_counter_never_lets_a_torn_read_through() {
    use loom::sync::atomic::{AtomicU32, Ordering};
    loom::model(|| {
        let counter = Arc::new(SeqCounter::new());
        let pair = Arc::new([AtomicU32::new(0), AtomicU32::new(0)]);
        let writer = {
            let (counter, pair) = (counter.clone(), pair.clone());
            thread::spawn(move || {
                counter.write(|| {
                    pair[0].store(1, Ordering::Relaxed);
                    pair[1].store(1, Ordering::Relaxed);
                });
            })
        };
        if let Some(((a, b), generation)) = counter.read(|| {
            (
                pair[0].load(Ordering::Relaxed),
                pair[1].load(Ordering::Relaxed),
            )
        }) {
            assert_eq!(a, b, "torn read accepted");
            assert_eq!(
                a, generation as u32,
                "values belong to the generation reported"
            );
        }
        writer.join().unwrap();
    });
}

/// The argument in the `SampleRing` docs: a window the reader accepts holds exactly the
/// samples written at those positions, even when the writer laps the reader. A 4-sample
/// ring publishing every 2 samples, a 2-sample window, sample n written as n + 1.
#[test]
fn sample_ring_accepts_only_windows_that_were_not_overwritten() {
    loom::model(|| {
        let ring = Arc::new(SampleRing::new(4, 2));
        let writer = {
            let ring = ring.clone();
            thread::spawn(move || {
                ring.write(&[1.0, 2.0]);
                ring.write(&[3.0, 4.0, 5.0, 6.0]);
            })
        };
        let mut out = [0.0_f32; 2];
        // Wait for a first window, then read once more while the writer may still run.
        for _ in 0..2 {
            let end = wait_for(|| ring.read_latest(&mut out));
            assert_eq!(
                out,
                [end as f32 - 1.0, end as f32],
                "window ending at {end}"
            );
        }
        writer.join().unwrap();
    });
}

#[test]
fn audio_ring_hands_whole_frames_over_in_order() {
    loom::model(|| {
        // Room for one frame and two to send, so the producer reuses the storage.
        let (mut tx, mut rx) = audio_ring(1, 2);
        let producer = thread::spawn(move || {
            for frame in 1..=2 {
                let value = frame as f32;
                while tx.push(&[[value], [-value]], 1) == 0 {
                    thread::yield_now();
                }
            }
        });
        for frame in 1..=2 {
            let mut out = [[0.0_f32; 1]; 2];
            wait_for(|| (rx.pop(&mut out, 1) == 1).then_some(()));
            assert_eq!(out, [[frame as f32], [-(frame as f32)]]);
        }
        producer.join().unwrap();
    });
}

#[test]
fn audio_ring_consumer_skips_to_a_frame_the_producer_names() {
    // A seek as the streaming reader does it: the producer says where fresh audio
    // starts, and the consumer drops what was queued before it.
    loom::model(|| {
        let (mut tx, mut rx) = audio_ring(2, 1);
        let fresh_from = Arc::new(loom::sync::atomic::AtomicU64::new(u64::MAX));
        let published = fresh_from.clone();
        let producer = thread::spawn(move || {
            tx.push(&[[1.0_f32]], 1);
            published.store(tx.pushed(), loom::sync::atomic::Ordering::Release);
            while tx.push(&[[2.0_f32]], 1) == 0 {
                thread::yield_now();
            }
        });
        let from = wait_for(|| {
            let from = fresh_from.load(loom::sync::atomic::Ordering::Acquire);
            (from != u64::MAX).then_some(from)
        });
        rx.skip_to(from);
        let mut out = [[0.0_f32; 1]];
        wait_for(|| (rx.pop(&mut out, 1) == 1).then_some(()));
        assert_eq!(out[0][0], 2.0);
        producer.join().unwrap();
    });
}
