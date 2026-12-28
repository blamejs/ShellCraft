//! Benchmarks of the rings, the slot pool and the coalescing queue, and a check that their steady
//! state allocates nothing.
//!
//! `cargo bench -p craft-queue` runs the allocation check, then the benchmarks. `cargo test -p
//! craft-queue` runs the allocation check and each benchmark once. The check counts every
//! allocation in the process with a counting global allocator and fails when a round after the
//! first allocates.

use std::alloc::System;
use std::hint::black_box;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use craft_queue::{Coalesce, Policy, Pool, Ring, TryRecvError, TrySendError, Wake};
use criterion::{Criterion, Throughput};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// The rounds of each steady-state allocation check.
const ROUNDS: usize = 10_000;

/// The size of the byte buffer each slot pool slot holds: 64 KiB.
const BURST: usize = 64 * 1024;

/// The items one iteration of the two-thread benchmark streams.
const STREAM: u64 = 1024;
const BATCH_MARKER: u64 = u64::MAX;

fn main() -> ExitCode {
    if let Err(e) = allocation_check() {
        eprintln!("allocation check: {e}");
        return ExitCode::FAILURE;
    }
    let mut c = Criterion::default().configure_from_args();
    let result = ring(&mut c).and_then(|()| pool(&mut c)).and_then(|()| coalesce(&mut c));
    c.final_summary();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("benchmark: {e}");
            ExitCode::FAILURE
        }
    }
}

/// A wake that does nothing. It measures what a wake costs the queue itself.
struct NoopWake;

impl Wake for NoopWake {
    fn wake(&self) {}
}

/// Unparks the thread it was set to.
#[derive(Default)]
struct ThreadWake(OnceLock<Thread>);

impl ThreadWake {
    fn set(&self, thread: Thread) {
        let _ = self.0.set(thread);
    }
}

impl Wake for ThreadWake {
    fn wake(&self) {
        if let Some(thread) = self.0.get() {
            thread.unpark();
        }
    }
}

/// A byte buffer and how many of its bytes are filled.
struct Burst {
    bytes: Box<[u8]>,
    len: usize,
}

fn burst() -> Burst {
    Burst { bytes: vec![0; BURST].into_boxed_slice(), len: 0 }
}

/// Fills the whole buffer.
fn read_into(burst: &mut Burst) -> Result<(), String> {
    if let Some(first) = burst.bytes.first_mut() {
        *first = first.wrapping_add(1);
    }
    burst.len = burst.bytes.len();
    Ok(())
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Runs `step` once, then [`ROUNDS`] more times while it counts the allocations in the process.
fn steady(name: &str, mut step: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    step()?;
    let region = Region::new(GLOBAL);
    for _ in 0..ROUNDS {
        step()?;
    }
    let change = region.change();
    let count = change.allocations + change.reallocations;
    if count > 0 {
        return Err(format!("{name}: {count} allocations in {ROUNDS} rounds"));
    }
    println!("allocation check: {name}: no allocation in {ROUNDS} rounds");
    Ok(())
}

fn allocation_check() -> Result<(), String> {
    let (tx, rx) = Ring::new(16).map_err(text)?.wake_consumer(Arc::new(NoopWake)).wake_producer(Arc::new(NoopWake)).single_producer::<u64>();
    steady("ring, send and receive", || {
        tx.try_send(1).map_err(text)?;
        rx.try_recv().map(drop).map_err(text)
    })?;

    let (tx, rx) = Ring::new(1).map_err(text)?.wake_consumer(Arc::new(NoopWake)).wake_producer(Arc::new(NoopWake)).single_producer::<u64>();
    steady("ring, a refused send to a full ring, then a receive", || {
        tx.try_send(1).map_err(text)?;
        match tx.try_send(2) {
            Err(TrySendError::Full(_)) => {}
            other => return Err(format!("the send to a full ring gave {other:?}")),
        }
        rx.try_recv().map(drop).map_err(text)
    })?;

    let (tx, rx) = Ring::new(4).map_err(text)?.policy(Policy::DropOldest).wake_consumer(Arc::new(NoopWake)).multi_producer::<u64>();
    let other = tx.clone();
    steady("ring with several producers, a send that drops the oldest item", || {
        tx.try_send(1).map_err(text)?;
        other.try_send(2).map_err(text)
    })?;
    drop(rx);

    let mut slots = Pool::new(24).map_err(text)?.wake(Arc::new(NoopWake)).build(burst);
    let (first, first_rx) = Ring::new(4).map_err(text)?.wake_consumer(Arc::new(NoopWake)).wake_producer(Arc::new(NoopWake)).single_producer();
    let (second, second_rx) = Ring::new(16).map_err(text)?.wake_consumer(Arc::new(NoopWake)).wake_producer(Arc::new(NoopWake)).single_producer();
    steady("slot pool, one burst on two rings", || {
        let slot = slots.try_fill(read_into)?.ok_or("no free slot")?;
        first.try_send(slot.clone()).map_err(text)?;
        second.try_send(slot).map_err(text)?;
        let a = first_rx.try_recv().map_err(text)?;
        let b = second_rx.try_recv().map_err(text)?;
        black_box(a.len + b.len);
        Ok(())
    })?;

    let (tx, rx) = Coalesce::new(8).map_err(text)?.wake_consumer(Arc::new(NoopWake)).build::<u64>();
    steady("coalescing queue, a send, a replacing send and a receive", || {
        tx.send(3, 1).map_err(text)?;
        tx.send(3, 2).map_err(text)?;
        rx.try_recv().map(drop).map_err(text)
    })?;

    let mut stream = Stream::start()?;
    stream.send(ROUNDS as u64)?;
    stream.wait_for_batch()?;
    let region = Region::new(GLOBAL);
    stream.send(10 * ROUNDS as u64)?;
    stream.wait_for_batch()?;
    let change = region.change();
    let received = stream.finish()?;
    let count = change.allocations + change.reallocations;
    if count > 0 {
        return Err(format!("ring between two threads: {count} allocations while {} items streamed", 10 * ROUNDS));
    }
    println!("allocation check: ring between two threads: no allocation while {} of {received} items streamed", 10 * ROUNDS);
    Ok(())
}

/// A ring of 1,024 from this thread to a consumer thread, with a wake on each side: each side
/// parks while the ring stops it.
struct Stream {
    tx: craft_queue::Producer<u64>,
    consumer: thread::JoinHandle<(u64, Instant)>,
    acknowledged: Arc<AtomicBool>,
}

impl Stream {
    fn start() -> Result<Stream, String> {
        let consumer_wake = Arc::new(ThreadWake::default());
        let producer_wake = Arc::new(ThreadWake::default());
        producer_wake.set(thread::current());
        let (tx, rx) =
            Ring::new(1024).map_err(text)?.wake_consumer(consumer_wake.clone()).wake_producer(producer_wake.clone()).single_producer::<u64>();
        let acknowledged = Arc::new(AtomicBool::new(false));
        let consumer_ack = Arc::clone(&acknowledged);
        let consumer = thread::spawn(move || {
            let mut received = 0u64;
            loop {
                match rx.try_recv() {
                    Ok(BATCH_MARKER) => {
                        consumer_ack.store(true, Ordering::Release);
                        producer_wake.wake();
                    }
                    Ok(item) => {
                        black_box(item);
                        received += 1;
                    }
                    Err(TryRecvError::Empty | TryRecvError::Contended) => thread::park(),
                    Err(TryRecvError::Closed) => return (received, Instant::now()),
                }
            }
        });
        consumer_wake.set(consumer.thread().clone());
        Ok(Stream { tx, consumer, acknowledged })
    }

    /// Sends `items` items, parking while the ring is full.
    fn send(&mut self, items: u64) -> Result<(), String> {
        for n in 0..items {
            self.send_item(n)?;
        }
        Ok(())
    }

    fn send_item(&self, mut item: u64) -> Result<(), String> {
        loop {
            match self.tx.try_send(item) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(back) | TrySendError::Contended(back)) => {
                    item = back;
                    thread::park();
                }
                Err(TrySendError::Closed(_)) => return Err("the consumer thread stopped".to_owned()),
            }
        }
    }

    fn wait_for_batch(&self) -> Result<(), String> {
        self.send_item(BATCH_MARKER)?;
        while !self.acknowledged.swap(false, Ordering::Acquire) {
            thread::park();
        }
        Ok(())
    }

    /// Closes the ring and waits for the consumer thread. Returns how many items it received.
    fn finish(self) -> Result<u64, String> {
        Ok(self.end()?.0)
    }

    fn end(self) -> Result<(u64, Instant), String> {
        drop(self.tx);
        self.consumer.join().map_err(|_| "the consumer thread panicked".to_owned())
    }
}

/// The time from the first of `items` sends through a new [`Stream`] to the consumer's last
/// receive.
fn stream(items: u64) -> Result<Duration, String> {
    let mut stream = Stream::start()?;
    let start = Instant::now();
    stream.send(items)?;
    let (_, end) = stream.end()?;
    Ok(end.saturating_duration_since(start))
}

fn ring(c: &mut Criterion) -> Result<(), String> {
    let mut group = c.benchmark_group("ring");
    group.throughput(Throughput::Elements(1));

    let (tx, rx) = Ring::new(1024).map_err(text)?.single_producer::<u64>();
    group.bench_function("send_receive", |b| {
        b.iter(|| {
            let _ = tx.try_send(black_box(1));
            black_box(rx.try_recv().ok())
        })
    });

    let (tx, rx) = Ring::new(1024).map_err(text)?.wake_consumer(Arc::new(NoopWake)).wake_producer(Arc::new(NoopWake)).single_producer::<u64>();
    group.bench_function("send_receive_with_wakes", |b| {
        b.iter(|| {
            let _ = tx.try_send(black_box(1));
            black_box(rx.try_recv().ok())
        })
    });

    let (tx, rx) = Ring::new(64).map_err(text)?.policy(Policy::DropOldest).single_producer::<u64>();
    for n in 0..64 {
        tx.try_send(n).map_err(text)?;
    }
    group.bench_function("send_drop_oldest", |b| b.iter(|| black_box(tx.try_send(black_box(1)).is_ok())));
    drop(rx);

    group.throughput(Throughput::Elements(STREAM));
    let mut failure = None;
    group.bench_function("two_threads", |b| {
        b.iter_custom(|iters| match stream(iters.saturating_mul(STREAM)) {
            Ok(took) => took,
            Err(e) => {
                failure.get_or_insert(e);
                Duration::ZERO
            }
        })
    });
    group.finish();
    match failure {
        Some(e) => Err(format!("ring/two_threads: {e}")),
        None => Ok(()),
    }
}

fn pool(c: &mut Criterion) -> Result<(), String> {
    let mut group = c.benchmark_group("pool");
    group.throughput(Throughput::Elements(1));
    let mut slots = Pool::new(24).map_err(text)?.build(burst);
    let (first, first_rx) = Ring::new(4).map_err(text)?.single_producer();
    let (second, second_rx) = Ring::new(16).map_err(text)?.single_producer();
    group.bench_function("burst_on_two_rings", |b| {
        b.iter(|| {
            if let Ok(Some(slot)) = slots.try_fill(read_into) {
                let _ = first.try_send(slot.clone());
                let _ = second.try_send(slot);
            }
            black_box(first_rx.try_recv().ok().map(|s| s.len));
            black_box(second_rx.try_recv().ok().map(|s| s.len))
        })
    });
    group.finish();
    Ok(())
}

fn coalesce(c: &mut Criterion) -> Result<(), String> {
    let mut group = c.benchmark_group("coalesce");
    group.throughput(Throughput::Elements(1));
    let (tx, rx) = Coalesce::new(64).map_err(text)?.build::<u64>();
    group.bench_function("send_receive", |b| {
        b.iter(|| {
            let _ = tx.send(black_box(7), 1);
            black_box(rx.try_recv().ok())
        })
    });
    tx.send(7, 0).map_err(text)?;
    group.bench_function("send_replacing", |b| b.iter(|| black_box(tx.send(black_box(7), 1).is_ok())));
    group.finish();
    Ok(())
}
