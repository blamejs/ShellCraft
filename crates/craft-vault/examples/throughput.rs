//! Measures the cost of the log's operations: signing and accepting entries, decoding them,
//! recording heads and building a report, and signing outbox batches.
//!
//! ```sh
//! cargo run --release -p craft-vault --example throughput
//! ```

use std::time::{Duration, Instant};

use craft_vault::{
    BatchLimits, DeviceId, Entry, EntryDraft, EntryHash, FRESH_HEAD_MS, HeadBook, ItemId, Log, MAX_BODY, Outbox, SignedHead, SigningKey, VaultId,
    WrapSecretKey,
};

const ENTRIES: usize = 10_000;

fn per_op(total: Duration, count: usize) -> String {
    format!("{:.2} µs", total.as_secs_f64() * 1e6 / count as f64)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vault = VaultId([1; 16]);
    let devices: Vec<(DeviceId, SigningKey)> = (1..=16u8).map(|n| (DeviceId([n; 16]), SigningKey::from_bytes(&[n; 32]))).collect();
    let (first, first_key) = &devices[0];
    let mut log = Log::new(vault, *first, first_key.verifying_key());

    let sign_next = |log: &Log, device: DeviceId, key: &SigningKey, draft: &EntryDraft| {
        let (sequence, previous) = log.head().map_or((0, EntryHash::ZERO), |h| (h.sequence + 1, h.hash));
        Entry::sign(vault, sequence, previous, device, key, draft)
    };
    for (n, (device, key)) in (1..=16u8).zip(&devices) {
        let wrap_key = WrapSecretKey::from_seed(&[n; 32]);
        let add = sign_next(&log, *first, first_key, &EntryDraft::device_add(*device, &key.verifying_key(), wrap_key.public_key(), 0));
        log.accept(&add)?;
    }

    for size in [256usize, 4096, MAX_BODY] {
        let draft = EntryDraft::item(ItemId([7; 16]), 1, EntryHash([9; 32]), vec![0x5A; size], 0)?;
        let start = Instant::now();
        let mut batch = Vec::with_capacity(ENTRIES);
        let mut scratch = log.clone();
        for i in 0..ENTRIES {
            let (device, key) = &devices[i % devices.len()];
            let entry = sign_next(&scratch, *device, key, &draft);
            scratch.accept(&entry)?;
            batch.push(entry);
        }
        let sign_and_accept = start.elapsed();

        let bytes: Vec<Vec<u8>> = batch.iter().map(Entry::to_bytes).collect();
        let start = Instant::now();
        let decoded: Vec<Entry> = bytes.iter().map(|b| Entry::from_bytes(b)).collect::<Result<_, _>>()?;
        let decode = start.elapsed();

        let mut fresh = log.clone();
        let start = Instant::now();
        for entry in &decoded {
            fresh.accept(entry)?;
        }
        let accept = start.elapsed();
        println!(
            "body {size} B: sign and accept {} per entry, decode {} per entry, accept (verify) {} per entry, {} entries",
            per_op(sign_and_accept, ENTRIES),
            per_op(decode, ENTRIES),
            per_op(accept, ENTRIES),
            ENTRIES
        );
    }

    let mut book = HeadBook::new(vault);
    let head_position = log.head().ok_or("empty log")?;
    let heads: Vec<SignedHead> = devices.iter().map(|(d, k)| SignedHead::sign(vault, *d, head_position, 1_000, k)).collect();
    let start = Instant::now();
    for head in &heads {
        book.record(&log, *head, 2_000)?;
    }
    let record = start.elapsed();
    let start = Instant::now();
    let rounds = 10_000;
    for _ in 0..rounds {
        std::hint::black_box(book.report(&log, *first, Some(Some(head_position)), 2_000, FRESH_HEAD_MS));
    }
    let report = start.elapsed();
    println!("heads: record {} per head, report over 16 devices {} each", per_op(record, heads.len()), per_op(report, rounds));

    let mut outbox = Outbox::default();
    for _ in 0..64 {
        outbox.push(EntryDraft::item(ItemId([3; 16]), 1, EntryHash::ZERO, vec![0; 4096], 0)?)?;
    }
    let start = Instant::now();
    let rounds = 1_000;
    for _ in 0..rounds {
        std::hint::black_box(outbox.batch(&log, *first, first_key, BatchLimits::default())?);
    }
    println!("outbox: one batch of 32 entries of 4 KiB {} each", per_op(start.elapsed(), rounds));
    Ok(())
}
