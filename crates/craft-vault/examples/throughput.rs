//! Measures the cost of the log's operations: signing and accepting entries, decoding them,
//! recording heads and building a report, signing outbox batches, sealing, wrapping, checking
//! and opening items, merging an item's versions, and building, decoding, verifying and starting
//! from a checkpoint and catching up on removed versions.
//!
//! ```sh
//! cargo run --release -p craft-vault --example throughput
//! ```

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use craft_vault::{
    Basis, BatchLimits, Class, DeviceId, Entry, EntryDraft, EntryHash, FRESH_HEAD_MS, HeadBook, Holder, ItemContext, ItemId, ItemKey, ItemVersions,
    Log, MAX_BODY, MergeRule, Opener, Outbox, Scope, SignedHead, SigningKey, Stamped, VaultId, VaultKey, WrapSecretKey, WrapStore, Writer,
    check_wraps, merge_fields, open_item, seal_under_vault_key, seal_wrapped, wrap_set_hash, wrap_to_scope,
};

const ENTRIES: usize = 10_000;

/// The entries held in memory at once: 16 MiB of bodies at the largest size, in each of three forms.
const CHUNK: usize = 256;

fn per_op(total: Duration, count: usize) -> String {
    format!("{:.2} µs", total.as_secs_f64() * 1e6 / count as f64)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vault = VaultId([1; 16]);
    let devices: Vec<(DeviceId, SigningKey)> = (1..=16u8).map(|n| (DeviceId([n; 16]), SigningKey::from_bytes(&[n; 32]))).collect();
    let (first, first_key) = &devices[0];
    let mut log = Log::new(vault, *first, first_key.verifying_key());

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
        let (mut sign_and_accept, mut decode, mut accept) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
        let (mut scratch, mut fresh) = (log.clone(), log.clone());
        for first in (0..ENTRIES).step_by(CHUNK) {
            let start = Instant::now();
            let mut batch = Vec::with_capacity(CHUNK);
            for i in first..ENTRIES.min(first + CHUNK) {
                let (device, key) = &devices[i % devices.len()];
                let entry = sign_next(&scratch, *device, key, &draft);
                scratch.accept(&entry)?;
                batch.push(entry);
            }
            sign_and_accept += start.elapsed();

            let bytes: Vec<Vec<u8>> = batch.iter().map(Entry::to_bytes).collect();
            let start = Instant::now();
            let decoded: Vec<Entry> = bytes.iter().map(|b| Entry::from_bytes(b)).collect::<Result<_, _>>()?;
            decode += start.elapsed();

            let start = Instant::now();
            for entry in &decoded {
                fresh.accept(entry)?;
            }
            accept += start.elapsed();
        }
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
        std::hint::black_box(outbox.batch(&log, &WrapStore::new(vault), *first, first_key, BatchLimits::default())?);
    }
    println!("outbox: one batch of 32 entries of 4 KiB {} each", per_op(start.elapsed(), rounds));

    let mut rng = ExampleRng(blake3::Hasher::new_derive_key("craft-vault throughput").finalize_xof());
    let item = ItemId([5; 16]);
    let context = ItemContext { vault, item, counter: 1, basis: Basis::default() };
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
    let mut wrapped = ItemVersions::new(item);
    wrapped.apply(&log, &entry)?;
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

    let mut store = WrapStore::new(vault);
    let wrap_set = store.insert(item, wraps)?;
    let mut outbox = Outbox::default();
    for counter in 0..64 {
        outbox.push(EntryDraft::item(item, counter + 2, wrap_set, entry.body().to_vec(), 0)?)?;
    }
    let rounds = 1_000;
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(outbox.batch(&log, &store, *first, first_key, BatchLimits::default())?);
    }
    let batch = start.elapsed();
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(outbox.stale(&log, &store));
    }
    println!(
        "outbox: one batch of 32 wrapped entries of 4 KiB checked against 16 devices {} each, stale over 64 drafts {} each",
        per_op(batch, rounds),
        per_op(start.elapsed(), rounds)
    );

    // Versions of one item: each of the 16 devices in turn writes a version that replaces every
    // current one, then all 16 write at once without seeing each other.
    let merged = ItemId([6; 16]);
    let mut scratch = log.clone();
    let mut tracker = ItemVersions::new(merged);
    let mut versions = Vec::with_capacity(ENTRIES + devices.len());
    let item_key = ItemKey::generate(&mut rng);
    let mut seal_version =
        |scratch: &mut Log, device: &DeviceId, key: &SigningKey, counter: u64, basis: Basis| -> Result<Entry, Box<dyn std::error::Error>> {
            let context = ItemContext { vault, item: merged, counter, basis };
            let body = seal_under_vault_key(&mut rng, &vault_key, &context, Class::Settings, 0, &item_key, &[0; 64])?;
            let entry = sign_next(&*scratch, *device, key, &EntryDraft::item(merged, counter, EntryHash::ZERO, body, 0)?);
            scratch.accept(&entry)?;
            Ok(entry)
        };
    for i in 0..ENTRIES {
        let (device, key) = &devices[i % devices.len()];
        let entry = seal_version(&mut scratch, device, key, tracker.next_counter(None)?, tracker.basis())?;
        tracker.apply(&scratch, &entry)?;
        versions.push(entry);
    }
    let counter = tracker.next_counter(None)?;
    for (device, key) in &devices {
        versions.push(seal_version(&mut scratch, device, key, counter, tracker.basis())?);
    }
    let start = Instant::now();
    let mut tracker = ItemVersions::new(merged);
    for entry in &versions {
        tracker.apply(&scratch, entry)?;
    }
    let apply = start.elapsed();
    let rounds = 10_000;
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(tracker.resolve(MergeRule::KeepBoth));
    }
    let resolve = start.elapsed();
    // 16 versions of 32 fields each, every field set by every version with its own stamp.
    let fields: Vec<BTreeMap<u32, Stamped<u64>>> =
        (0..16u64).map(|v| (0..32u32).map(|f| (f, Stamped { stamp: (v * 7 + u64::from(f)) % 16, value: v })).collect()).collect();
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(merge_fields(&fields));
    }
    println!(
        "merge: apply {} versions {} each, resolve 16 current versions {} each, merge 32 fields of 16 versions {} each",
        versions.len(),
        per_op(apply, versions.len()),
        per_op(resolve, rounds),
        per_op(start.elapsed(), rounds)
    );

    // A checkpoint of 1,001 items: the wrapped one above, and 1,000 with one version from each of
    // two devices in conflict, after the 16 devices and the recovery key.
    let items = 1_001u32;
    let mut scratch = log.clone();
    let mut trackers = Vec::with_capacity(items as usize);
    trackers.push(wrapped.clone());
    for i in 1..items {
        let mut id = [0u8; 16];
        id[..4].copy_from_slice(&i.to_be_bytes());
        let item = ItemId(id);
        let mut tracker = ItemVersions::new(item);
        for (device, key) in &devices[..2] {
            let context = ItemContext { vault, item, counter: 1, basis: Basis::default() };
            let body = seal_under_vault_key(&mut rng, &vault_key, &context, Class::Settings, 0, &item_key, &[0; 64])?;
            let entry = sign_next(&scratch, *device, key, &EntryDraft::item(item, 1, EntryHash::ZERO, body, 0)?);
            scratch.accept(&entry)?;
            tracker.apply(&scratch, &entry)?;
        }
        trackers.push(tracker);
    }
    let rounds = 20;
    let start = Instant::now();
    let mut checkpoint = None;
    for _ in 0..rounds {
        checkpoint = Some(craft_vault::Checkpoint::build(&scratch, &trackers)?);
    }
    let build = start.elapsed();
    let checkpoint = checkpoint.ok_or("no checkpoint")?;
    let signatures = [checkpoint.sign(devices[0].0, &devices[0].1), checkpoint.sign(devices[1].0, &devices[1].1)];
    let bytes = checkpoint.to_bytes();
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(craft_vault::Checkpoint::from_bytes(&bytes)?);
    }
    let decode = start.elapsed();
    let enrollment = craft_vault::Enrollment {
        vault,
        first_device: *first,
        first_key: first_key.verifying_key(),
        device: devices[1].0,
        key: devices[1].1.verifying_key(),
        head: checkpoint.position(),
        key_entries: craft_vault::KeyEntryList::of(&scratch),
    };
    let start = Instant::now();
    let mut verified = None;
    for _ in 0..rounds {
        verified = Some(checkpoint.verify(&enrollment, &signatures)?);
    }
    let verify = start.elapsed();
    let verified = verified.ok_or("no checkpoint")?;
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(checkpoint.verify_with_log(&scratch, &signatures)?);
    }
    let with_log = start.elapsed();
    // A checkpoint before the last 2,000 entries, whose hashes the new log expects.
    let early = craft_vault::Checkpoint::build(&log, [&wrapped])?;
    let early_signatures = [early.sign(devices[0].0, &devices[0].1), early.sign(devices[1].0, &devices[1].1)];
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(Log::from_checkpoint(&early.verify_with_log(&scratch, &early_signatures)?));
    }
    println!(
        "checkpoint against a log of {} entries: verify at its head {}, verify and restart {} entries behind it {} each",
        scratch.len(),
        per_op(with_log, rounds),
        scratch.len() - log.len(),
        per_op(start.elapsed(), rounds)
    );
    let start = Instant::now();
    for _ in 0..rounds {
        let started = Log::from_checkpoint(&verified);
        for tracker in &trackers {
            std::hint::black_box(ItemVersions::from_checkpoint(&verified, &started, tracker.item())?);
        }
    }
    println!(
        "checkpoint of {items} items ({} B): build {}, decode {}, verify with 2 signatures {}, start the log and every tracker {} each",
        bytes.len(),
        per_op(build, rounds),
        per_op(decode, rounds),
        per_op(verify, rounds),
        per_op(start.elapsed(), rounds)
    );
    benchmark_tombstone_catchup(&scratch, &trackers, &devices[0], &devices[1])?;
    Ok(())
}

fn sign_next(log: &Log, device: DeviceId, key: &SigningKey, draft: &EntryDraft) -> Entry {
    let (sequence, previous) = log.head().map_or((0, EntryHash::ZERO), |head| (head.sequence + 1, head.hash));
    Entry::sign(log.vault(), sequence, previous, device, key, draft)
}

fn benchmark_tombstone_catchup(
    prefix: &Log,
    retained: &[ItemVersions],
    (writer, signing_key): &(DeviceId, SigningKey),
    (cosigner, cosigner_key): &(DeviceId, SigningKey),
) -> Result<(), Box<dyn std::error::Error>> {
    const TOMBSTONES: usize = 64;
    const ROUNDS: usize = 40;

    let mut latest = prefix.clone();
    let item = ItemId([0xFD; 16]);
    let mut versions = ItemVersions::new(item);
    let mut tombstones = Vec::with_capacity(TOMBSTONES);
    let mut rng = ExampleRng(blake3::Hasher::new_derive_key("craft-vault catch-up fixture").finalize_xof());
    let vault_key = VaultKey::from_bytes(&[0x13; 32]);
    let item_key = ItemKey::generate(&mut rng);
    for _ in 0..TOMBSTONES {
        let counter = versions.next_counter(None)?;
        let context = ItemContext { vault: latest.vault(), item, counter, basis: versions.basis() };
        let body = seal_under_vault_key(&mut rng, &vault_key, &context, Class::Settings, 0, &item_key, &[0; 64])?;
        let entry = sign_next(&latest, *writer, signing_key, &EntryDraft::item(item, counter, EntryHash::ZERO, body, 0)?);
        latest.accept(&entry)?;
        versions.apply(&latest, &entry)?;
        tombstones.push(entry.tombstone());
    }
    let delete = sign_next(&latest, *writer, signing_key, &EntryDraft::delete(item, latest.len(), 0));
    latest.accept(&delete)?;
    versions.apply(&latest, &delete)?;
    let checkpoint = craft_vault::Checkpoint::build(&latest, retained.iter().chain([&versions]))?;
    let signatures = [checkpoint.sign(*writer, signing_key), checkpoint.sign(*cosigner, cosigner_key)];
    let verified = checkpoint.verify_with_log(prefix, &signatures)?;
    let (first, remaining) = tombstones.split_first().ok_or("the benchmark contains no tombstones")?;
    let (mut binding, mut replay) = (Duration::ZERO, Duration::ZERO);
    for _ in 0..ROUNDS {
        let mut catching_up = prefix.clone();
        let start = Instant::now();
        catching_up.accept_tombstone(first, &verified)?;
        binding += start.elapsed();
        let start = Instant::now();
        for tombstone in remaining {
            catching_up.accept_tombstone(tombstone, &verified)?;
        }
        replay += start.elapsed();
        catching_up.accept(&delete)?;
        if catching_up.head() != Some(checkpoint.position()) {
            return Err("the replay did not reach the checkpoint".into());
        }
    }
    println!(
        "checkpoint catch-up ({} retained items, {TOMBSTONES} tombstones): first {}, subsequent {} each",
        retained.len(),
        per_op(binding, ROUNDS),
        per_op(replay, ROUNDS * remaining.len()),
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
