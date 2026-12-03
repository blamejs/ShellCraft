//! Measures the cost of the log's operations: signing and accepting entries, decoding them,
//! recording heads and building a report, signing outbox batches, sealing, wrapping, checking
//! and opening items, and merging an item's versions.
//!
//! ```sh
//! cargo run --release -p craft-vault --example throughput
//! ```

use std::time::{Duration, Instant};

use craft_vault::{
    BatchLimits, Class, DeviceId, Entry, EntryDraft, EntryHash, FRESH_HEAD_MS, HeadBook, Holder, ItemContext, ItemId, ItemKey, ItemVersions, Log,
    MAX_BODY, MergeRule, Opener, Outbox, Scope, SignedHead, SigningKey, VaultId, VaultKey, WrapSecretKey, Writer, check_wraps, open_item,
    seal_under_vault_key, seal_wrapped, split_frame, wrap_set_hash, wrap_to_scope,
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
    // The recovery key is set in the entry after the first device's add, when the vault is created.
    let recovery = WrapSecretKey::from_seed(&[0xEE; 32]);
    for (n, (device, key)) in (1..=16u8).zip(&devices) {
        let wrap_key = WrapSecretKey::from_seed(&[n; 32]);
        let add = sign_next(&log, *first, first_key, &EntryDraft::device_add(*device, &key.verifying_key(), wrap_key.public_key(), 0));
        log.accept(&add)?;
        if n == 1 {
            log.accept(&sign_next(&log, *first, first_key, &EntryDraft::recovery_key(recovery.public_key(), 0)))?;
        }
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

    let mut rng = ExampleRng(blake3::Hasher::new_derive_key("craft-vault throughput").finalize_xof());
    let item = ItemId([5; 16]);
    let context = ItemContext { vault, item, counter: 1 };
    let content = vec![0x5A; 4096];
    let key = ItemKey::generate(&mut rng);
    let vault_key = VaultKey::from_bytes(&[0x77; 32]);
    let rounds = 1_000;
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(seal_under_vault_key(&mut rng, &vault_key, &context, Class::Settings, 0, &key, &content)?);
    }
    let seal_vault = start.elapsed();
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(seal_wrapped(&mut rng, &context, Class::Secret, 0, &Scope::AllDevices, &key, &content)?);
    }
    println!("items: seal 4 KiB under the vault key {}, seal 4 KiB for wrapping {}", per_op(seal_vault, rounds), per_op(start.elapsed(), rounds));

    let writer = Writer { log: &log, device: *first, signing_key: first_key, epoch: 0 };
    let rounds = 20;
    let start = Instant::now();
    let mut wraps = Vec::new();
    for _ in 0..rounds {
        wraps = wrap_to_scope(&mut rng, &writer, item, 0, &Scope::AllDevices, &key)?;
    }
    let wrap = start.elapsed();
    let body = seal_wrapped(&mut rng, &context, Class::Secret, 0, &Scope::AllDevices, &key, &content)?;
    let entry = sign_next(&log, *first, first_key, &EntryDraft::item(item, 1, wrap_set_hash(&wraps), body, 0)?);
    log.accept(&entry)?;
    let start = Instant::now();
    for _ in 0..rounds {
        check_wraps(&log, &entry, &wraps)?;
    }
    let check = start.elapsed();
    let holder = WrapSecretKey::from_seed(&[16; 32]);
    let opener = Opener { log: &log, holder: Holder::Device(devices[15].0, &holder), vault_key: None, min_epoch: 0 };
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(open_item(&opener, &entry, &wraps)?);
    }
    println!(
        "items: wrap to 16 devices and the recovery key {} per set, check the 17 wraps {} per set, open 4 KiB {} each",
        per_op(wrap, rounds),
        per_op(check, rounds),
        per_op(start.elapsed(), rounds)
    );

    // Versions of one item: each of the 16 devices in turn writes a version that replaces every
    // current one, then all 16 write at once without seeing each other.
    let merged = ItemId([6; 16]);
    let mut scratch = log.clone();
    let mut tracker = ItemVersions::new(merged);
    let mut versions = Vec::with_capacity(ENTRIES + devices.len());
    for i in 0..ENTRIES {
        let (device, key) = &devices[i % devices.len()];
        let basis = tracker.basis();
        let entry = sign_next(&scratch, *device, key, &EntryDraft::item(merged, tracker.next_counter(None)?, EntryHash::ZERO, vec![0; 64], 0)?);
        scratch.accept(&entry)?;
        tracker.apply(&scratch, &entry, &basis)?;
        versions.push((entry, basis));
    }
    let concurrent = tracker.basis();
    let counter = tracker.next_counter(None)?;
    for (device, key) in &devices {
        let entry = sign_next(&scratch, *device, key, &EntryDraft::item(merged, counter, EntryHash::ZERO, vec![0; 64], 0)?);
        scratch.accept(&entry)?;
        versions.push((entry, concurrent.clone()));
    }
    let frames: Vec<_> = versions.iter().map(|(_, basis)| basis.frame(&content)).collect();
    let start = Instant::now();
    for frame in &frames {
        std::hint::black_box(split_frame(frame)?);
    }
    let split = start.elapsed();
    let start = Instant::now();
    let mut tracker = ItemVersions::new(merged);
    for (entry, basis) in &versions {
        tracker.apply(&scratch, entry, basis)?;
    }
    let apply = start.elapsed();
    let rounds = 10_000;
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(tracker.resolve(MergeRule::KeepBoth));
    }
    println!(
        "merge: read a basis frame {} each, apply {} versions {} each, resolve 16 current versions {} each",
        per_op(split, frames.len()),
        versions.len(),
        per_op(apply, versions.len()),
        per_op(start.elapsed(), rounds)
    );
    Ok(())
}

/// A deterministic generator for the measurements: BLAKE3's output stream.
struct ExampleRng(blake3::OutputReader);

impl rand_core::TryRng for ExampleRng {
    type Error = std::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        let mut b = [0u8; 4];
        self.0.fill(&mut b);
        Ok(u32::from_le_bytes(b))
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        let mut b = [0u8; 8];
        self.0.fill(&mut b);
        Ok(u64::from_le_bytes(b))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        self.0.fill(dst);
        Ok(())
    }
}

impl rand_core::TryCryptoRng for ExampleRng {}
