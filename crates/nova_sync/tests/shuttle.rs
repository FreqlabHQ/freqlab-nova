//! Randomized schedule checks of what the loom models are too small to reach: rings that
//! wrap many times, long sequences, two producers and two consumers on one `SpscRing`,
//! readers of a `SampleRing` the writer laps. Shuttle runs each body under many random
//! and PCT (probabilistic concurrency testing) schedules instead of all of them, so the
//! bodies can be large; it doesn't model weak memory, which stays loom's and Miri's job.
//!
//! ```text
//! RUSTFLAGS="--cfg shuttle" cargo test -p nova_sync --test shuttle --release --target-dir target/shuttle
//! ```
#![cfg(shuttle)]

use std::collections::BTreeSet;

use nova_sync::{
    FrameRing, Handoff, SampleRing, SeqCounter, SpscRing, audio_ring, slot_ring, spsc,
};
use shuttle::sync::Arc;
use shuttle::sync::atomic::{AtomicU32, Ordering};
use shuttle::thread;

/// Random schedules, then PCT schedules (which find bugs needing a few specific
/// preemptions far more often than uniform random ones).
fn check(body: impl Fn() + Send + Sync + 'static) {
    let body = std::sync::Arc::new(body);
    let random = body.clone();
    shuttle::check_random(move || random(), 2_000);
    shuttle::check_pct(move || body(), 2_000, 3);
}

fn wait_for<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    loop {
        if let Some(value) = poll() {
            return value;
        }
        thread::yield_now();
    }
}

#[test]
fn a_channel_keeps_order_over_many_laps() {
    check(|| {
        let (mut tx, mut rx) = spsc::channel::<Box<u32>>(3);
        let producer = thread::spawn(move || {
            for value in 0..60 {
                let mut value = Box::new(value);
                while let Err(back) = tx.push(value) {
                    value = back;
                    thread::yield_now();
                }
            }
        });
        for expected in 0..60 {
            assert_eq!(*wait_for(|| rx.pop()), expected);
        }
        producer.join().unwrap();
        assert!(rx.pop().is_none());
    });
}

#[test]
fn a_shared_ring_with_two_producers_and_two_consumers_loses_and_repeats_nothing() {
    check(|| {
        let ring = Arc::new(SpscRing::<u32>::new(2));
        let producers: Vec<_> = (0..2_u32)
            .map(|producer| {
                let ring = ring.clone();
                thread::spawn(move || {
                    (0..8)
                        .map(|n| producer * 100 + n)
                        .filter(|&value| ring.push(value))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let consumers: Vec<_> = (0..2)
            .map(|_| {
                let ring = ring.clone();
                thread::spawn(move || {
                    let mut got = Vec::new();
                    for _ in 0..8 {
                        if let Some(value) = ring.pop() {
                            got.push(value);
                        }
                        thread::yield_now();
                    }
                    got
                })
            })
            .collect();
        let pushed: Vec<u32> = producers
            .into_iter()
            .flat_map(|p| p.join().unwrap())
            .collect();
        let mut popped: Vec<u32> = consumers
            .into_iter()
            .flat_map(|c| c.join().unwrap())
            .collect();
        while let Some(value) = ring.pop() {
            popped.push(value);
        }
        let unique: BTreeSet<u32> = popped.iter().copied().collect();
        assert_eq!(unique.len(), popped.len(), "a value came out twice");
        assert_eq!(
            unique,
            pushed.into_iter().collect::<BTreeSet<_>>(),
            "accepted values and popped values differ"
        );
    });
}

/// Sample n is written as n + 1 into an 8-sample ring publishing every 2 samples, over
/// six laps; two readers check every window they accept.
#[test]
fn sample_ring_readers_accept_only_intact_windows_while_the_writer_laps_them() {
    check(|| {
        let ring = Arc::new(SampleRing::new(8, 2));
        let writer = {
            let ring = ring.clone();
            thread::spawn(move || {
                let mut next = 1.0_f32;
                for length in [1, 3, 2, 5, 4, 2, 6, 3, 7, 1, 5, 4, 3, 2] {
                    let block: Vec<f32> = (0..length).map(|i| next + i as f32).collect();
                    next += length as f32;
                    ring.write(&block);
                    thread::yield_now();
                }
            })
        };
        let readers: Vec<_> = [2_usize, 4]
            .into_iter()
            .map(|window| {
                let ring = ring.clone();
                thread::spawn(move || {
                    let mut out = vec![0.0_f32; window];
                    for _ in 0..6 {
                        if let Some(end) = ring.read_latest(&mut out) {
                            let expected: Vec<f32> = (0..window)
                                .map(|i| (end as usize - window + i + 1) as f32)
                                .collect();
                            assert_eq!(out, expected, "window ending at {end}");
                        }
                        let start = ring.oldest_readable();
                        if ring.copy_range(start, &mut out[..2]) {
                            assert_eq!(out[..2], [start as f32 + 1.0, start as f32 + 2.0]);
                        }
                        thread::yield_now();
                    }
                })
            })
            .collect();
        writer.join().unwrap();
        for reader in readers {
            reader.join().unwrap();
        }
    });
}

/// Messages of every length from empty to most of the storage, through a ring small
/// enough that the bytes wrap and both the header ring and the storage fill: each arrives
/// once, in order, with its own header and bytes.
#[test]
fn a_frame_ring_keeps_messages_whole_and_in_order_over_many_laps() {
    check(|| {
        const MESSAGES: u32 = 40;
        let ring = Arc::new(FrameRing::<u32>::new(2, 7));
        let producer = {
            let ring = ring.clone();
            thread::spawn(move || {
                for index in 0..MESSAGES {
                    let message = [index as u8; 5];
                    while !ring.push(index, &message[..index as usize % 6]) {
                        thread::yield_now();
                    }
                }
            })
        };
        let mut out = Vec::with_capacity(5);
        for index in 0..MESSAGES {
            out.clear();
            let frame = wait_for(|| ring.pop_into(&mut out));
            assert_eq!((frame.header, frame.copied), (index, true));
            assert_eq!(out, vec![index as u8; index as usize % 6]);
        }
        producer.join().unwrap();
        assert!(ring.is_empty());
    });
}

#[test]
fn a_slot_ring_publishes_long_runs_of_finished_packets_in_order() {
    check(|| {
        let (mut writer, mut reader) = slot_ring(2, || [0_u32; 3]);
        let thread = thread::spawn(move || {
            for value in 1..=30 {
                while writer
                    .write::<(), ()>(|slot| {
                        *slot = [value; 3];
                        Ok(())
                    })
                    .is_err()
                {
                    thread::yield_now();
                }
            }
        });
        for value in 1..=30 {
            assert_eq!(wait_for(|| reader.read(|slot| *slot)), [value; 3]);
        }
        thread.join().unwrap();
    });
}

#[test]
fn a_handoff_carries_a_stream_of_values_without_leaks_or_double_frees() {
    check(|| {
        let handoff = Arc::new(Handoff::<[u32; 2]>::new());
        let audio = {
            let handoff = handoff.clone();
            thread::spawn(move || {
                let mut last = 0;
                while last < 20 {
                    if let Some(value) = handoff.take() {
                        assert_eq!(value[0], value[1], "torn value");
                        assert!(value[0] > last, "an older value after a newer one");
                        last = value[0];
                        if let Err(kept) = handoff.retire(value) {
                            drop(kept);
                        }
                    }
                    thread::yield_now();
                }
            })
        };
        for value in 1..=20 {
            handoff.publish(Box::new([value, value]));
            handoff.collect();
            thread::yield_now();
        }
        audio.join().unwrap();
        handoff.collect();
        handoff.clear_pending();
    });
}

#[test]
fn a_seq_counter_rejects_every_torn_read_over_many_writes() {
    check(|| {
        let counter = Arc::new(SeqCounter::new());
        let pair = Arc::new([AtomicU32::new(0), AtomicU32::new(0)]);
        let writer = {
            let (counter, pair) = (counter.clone(), pair.clone());
            thread::spawn(move || {
                for value in 1..=10 {
                    counter.write(|| {
                        pair[0].store(value, Ordering::Relaxed);
                        thread::yield_now();
                        pair[1].store(value, Ordering::Relaxed);
                    });
                }
            })
        };
        let mut last = 0;
        for _ in 0..10 {
            if let Some(((a, b), generation)) = counter.read(|| {
                (
                    pair[0].load(Ordering::Relaxed),
                    pair[1].load(Ordering::Relaxed),
                )
            }) {
                assert_eq!(a, b, "torn read accepted");
                assert_eq!(a as u64, generation, "values of another generation");
                assert!(generation >= last, "generation went backwards");
                last = generation;
            }
            thread::yield_now();
        }
        writer.join().unwrap();
    });
}

/// Blocks of uneven sizes through a small audio ring for many laps: every frame arrives
/// once, in order, with its channels together.
#[test]
fn an_audio_ring_keeps_frames_whole_and_in_order_over_many_laps() {
    check(|| {
        const FRAMES: usize = 60;
        let (mut tx, mut rx) = audio_ring(5, 2);
        let producer = thread::spawn(move || {
            let mut next = 0;
            while next < FRAMES {
                let len = (next % 3 + 1).min(FRAMES - next);
                let left: Vec<f32> = (next..next + len).map(|n| n as f32).collect();
                let right: Vec<f32> = left.iter().map(|sample| -sample).collect();
                let pushed = tx.push(&[&left, &right], len);
                next += pushed;
                if pushed < len {
                    thread::yield_now();
                }
            }
        });
        let mut expected = 0;
        while expected < FRAMES {
            let mut out = [[0.0_f32; 4]; 2];
            let count = rx.pop(&mut out, 4);
            for n in 0..count {
                assert_eq!(out[0][n], expected as f32);
                assert_eq!(out[1][n], -(expected as f32));
                expected += 1;
            }
            if count == 0 {
                thread::yield_now();
            }
        }
        producer.join().unwrap();
    });
}

/// Repeated seeks as the streaming reader does them: for each, the producer names the
/// frame fresh audio starts at and the consumer skips to it, so nothing queued before a
/// seek is ever read after it.
#[test]
fn an_audio_ring_consumer_never_reads_frames_from_before_a_seek() {
    use shuttle::sync::atomic::AtomicU64;
    check(|| {
        const SEEKS: u64 = 6;
        let (mut tx, mut rx) = audio_ring(4, 1);
        let requested = Arc::new(AtomicU64::new(0));
        let ready = Arc::new(AtomicU64::new(0));
        let fresh_from = Arc::new(AtomicU64::new(0));
        let (asked, done, from) = (requested.clone(), ready.clone(), fresh_from.clone());
        let producer = thread::spawn(move || {
            let mut generation = 0;
            loop {
                let wanted = asked.load(Ordering::Acquire);
                if wanted != generation {
                    generation = wanted;
                    from.store(tx.pushed(), Ordering::Relaxed);
                    done.store(generation, Ordering::Release);
                }
                // Every frame carries the generation it was decoded for. A full ring
                // drops it, until the consumer's skip makes room.
                let pushed = tx.push(&[[generation as f32]], 1);
                if generation == SEEKS && pushed == 1 {
                    return;
                }
                thread::yield_now();
            }
        });
        for generation in 1..=SEEKS {
            requested.store(generation, Ordering::Release);
            wait_for(|| (ready.load(Ordering::Acquire) == generation).then_some(()));
            rx.skip_to(fresh_from.load(Ordering::Relaxed));
            let mut out = [[0.0_f32; 1]];
            wait_for(|| (rx.pop(&mut out, 1) == 1).then_some(()));
            assert_eq!(out[0][0], generation as f32);
        }
        producer.join().unwrap();
    });
}
