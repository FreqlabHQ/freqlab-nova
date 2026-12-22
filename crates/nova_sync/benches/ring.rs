//! Queue costs: two-thread streaming and round trips, the audio thread's per-block pattern
//! (a few values pushed, then drained on one thread), and polling an empty queue.
//!
//! `cargo bench -p nova_sync --bench ring`. Medians of 7 runs, nanoseconds.

#![expect(
    clippy::unwrap_used,
    clippy::print_stdout,
    reason = "a benchmark: a thread that panicked ends it, as a failed test does, and its \
              table is its output"
)]

use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use nova_sync::{SpscRing, spsc};

const STREAM: u64 = 5_000_000;
const ROUND_TRIPS: u64 = 200_000;
const CAPACITY: usize = 1024;

trait Queue: Send + 'static {
    type Producer: Send + 'static;
    type Consumer: Send + 'static;
    fn make(capacity: usize) -> (Self::Producer, Self::Consumer);
    fn push(producer: &mut Self::Producer, value: u64) -> bool;
    fn pop(consumer: &mut Self::Consumer) -> Option<u64>;
}

struct Shared;
impl Queue for Shared {
    type Producer = Arc<SpscRing<u64>>;
    type Consumer = Arc<SpscRing<u64>>;
    fn make(capacity: usize) -> (Self::Producer, Self::Consumer) {
        let ring = Arc::new(SpscRing::new(capacity));
        (ring.clone(), ring)
    }
    fn push(producer: &mut Self::Producer, value: u64) -> bool {
        producer.try_push(value).is_ok()
    }
    fn pop(consumer: &mut Self::Consumer) -> Option<u64> {
        consumer.pop()
    }
}

struct Channel;
impl Queue for Channel {
    type Producer = spsc::Producer<u64>;
    type Consumer = spsc::Consumer<u64>;
    fn make(capacity: usize) -> (Self::Producer, Self::Consumer) {
        spsc::channel(capacity)
    }
    fn push(producer: &mut Self::Producer, value: u64) -> bool {
        producer.push(value).is_ok()
    }
    fn pop(consumer: &mut Self::Consumer) -> Option<u64> {
        consumer.pop()
    }
}

fn stream<Q: Queue>() -> f64 {
    let (mut producer, mut consumer) = Q::make(CAPACITY);
    let reader = std::thread::spawn(move || {
        let (mut sum, mut got) = (0_u64, 0);
        while got < STREAM {
            match Q::pop(&mut consumer) {
                Some(value) => {
                    sum = sum.wrapping_add(value);
                    got += 1;
                }
                None => std::hint::spin_loop(),
            }
        }
        sum
    });
    let start = Instant::now();
    for value in 0..STREAM {
        while !Q::push(&mut producer, value) {
            std::hint::spin_loop();
        }
    }
    black_box(reader.join().unwrap());
    start.elapsed().as_nanos() as f64 / STREAM as f64
}

fn round_trip<Q: Queue>() -> f64 {
    let (mut there, mut arriving) = Q::make(CAPACITY);
    let (mut back, mut returning) = Q::make(CAPACITY);
    let echo = std::thread::spawn(move || {
        for _ in 0..ROUND_TRIPS {
            let value = loop {
                if let Some(value) = Q::pop(&mut arriving) {
                    break value;
                }
                std::hint::spin_loop();
            };
            while !Q::push(&mut back, value) {}
        }
    });
    let start = Instant::now();
    for value in 0..ROUND_TRIPS {
        while !Q::push(&mut there, value) {}
        while Q::pop(&mut returning).is_none() {
            std::hint::spin_loop();
        }
    }
    echo.join().unwrap();
    start.elapsed().as_nanos() as f64 / ROUND_TRIPS as f64
}

/// 16 values pushed and drained on one thread, per value.
fn per_block<Q: Queue>() -> f64 {
    let (mut producer, mut consumer) = Q::make(CAPACITY);
    const BLOCKS: u64 = 500_000;
    let start = Instant::now();
    for block in 0..BLOCKS {
        for value in 0..16 {
            Q::push(&mut producer, black_box(value + block));
        }
        let mut sum = 0;
        while let Some(value) = Q::pop(&mut consumer) {
            sum += value;
        }
        black_box(sum);
    }
    start.elapsed().as_nanos() as f64 / (BLOCKS * 16) as f64
}

/// One poll of an empty queue (what the audio thread does for most queues, most blocks).
fn empty_poll<Q: Queue>() -> f64 {
    let (_producer, mut consumer) = Q::make(CAPACITY);
    const POLLS: u64 = 20_000_000;
    let start = Instant::now();
    for _ in 0..POLLS {
        black_box(Q::pop(black_box(&mut consumer)));
    }
    start.elapsed().as_nanos() as f64 / POLLS as f64
}

fn median(run: impl Fn() -> f64) -> f64 {
    let mut times: Vec<f64> = (0..7).map(|_| run()).collect();
    times.sort_by(f64::total_cmp);
    times[times.len() / 2]
}

fn row<Q: Queue>(name: &str) {
    println!(
        "{name:<16} stream {:6.2} ns/value  round trip {:6.1} ns  per block {:5.2} ns/value  empty poll {:5.2} ns",
        median(stream::<Q>),
        median(round_trip::<Q>),
        median(per_block::<Q>),
        median(empty_poll::<Q>),
    );
}

fn main() {
    row::<Shared>("SpscRing");
    row::<Channel>("spsc::channel");
}
