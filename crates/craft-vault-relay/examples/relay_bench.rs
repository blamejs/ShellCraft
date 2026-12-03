//! Prints the time per request of the relay's state machine over a `MemoryStore`: appends of one
//! entry and of a full batch, a read of a full page, and publishing a head.
//!
//! Run with `cargo run --release -p craft-vault-relay --example relay_bench`.

use std::future::Future;
use std::hint::black_box;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use craft_vault_relay::relay::MAX_BATCH;
use craft_vault_relay::{
    Clock, DeviceId, Endpoint, EntryFormat, EntryView, Environment, LogHead, MemoryStore, Relay, Request, Route, VaultId, Verifier, body_hash, frame,
    sign,
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

const NOW: u64 = 1_800_000_000;
const HOST: &str = "vault.example";
const VAULT: VaultId = VaultId::from_bytes([0xa7; 16]);
const ENTRY_PAYLOAD: usize = 4096;

/// Entries of the form: vault, position, previous hash, device, an add flag with the added device
/// and key, a payload, and a signature over everything before it.
struct Format;

impl EntryFormat for Format {
    fn read(&self, entry: &[u8]) -> Option<EntryView> {
        let fields = entry.get(..entry.len().checked_sub(64)?)?;
        let (vault, rest) = fields.split_first_chunk::<16>()?;
        let (position, rest) = rest.split_first_chunk::<8>()?;
        let (previous, rest) = rest.split_first_chunk::<32>()?;
        let (device, rest) = rest.split_first_chunk::<16>()?;
        let (flag, rest) = rest.split_first()?;
        let added = match flag {
            0 => None,
            _ => {
                let (id, rest) = rest.split_first_chunk::<16>()?;
                Some((DeviceId::from_bytes(*id), *rest.first_chunk::<32>()?))
            }
        };
        let hash = *blake3::hash(entry).as_bytes();
        Some(EntryView {
            vault: VaultId::from_bytes(*vault),
            position: u64::from_be_bytes(*position),
            previous: *previous,
            hash,
            device: DeviceId::from_bytes(*device),
            added,
        })
    }

    fn signed_by(&self, entry: &[u8], key: &VerifyingKey) -> bool {
        let Some((fields, signature)) = entry.len().checked_sub(64).map(|at| entry.split_at(at)) else { return false };
        <[u8; 64]>::try_from(signature).is_ok_and(|s| key.verify_strict(fields, &Signature::from_bytes(&s)).is_ok())
    }
}

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> u64 {
        NOW
    }
}

fn entry(key: &SigningKey, device: DeviceId, head: LogHead, added: Option<[u8; 32]>, payload: usize) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(VAULT.as_bytes());
    out.extend_from_slice(&head.len.to_be_bytes());
    out.extend_from_slice(&head.hash);
    out.extend_from_slice(device.as_bytes());
    match added {
        None => out.push(0),
        Some(public) => {
            out.push(1);
            out.extend_from_slice(device.as_bytes());
            out.extend_from_slice(&public);
        }
    }
    out.resize(out.len() + payload, 0x5a);
    let signature = key.sign(&out).to_bytes();
    out.extend_from_slice(&signature);
    out
}

/// Runs a future whose store calls finish when first polled.
fn run<F: Future>(future: F) -> Option<F::Output> {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => Some(output),
        Poll::Pending => None,
    }
}

/// Requests prepared before the clock starts, so that only the relay's work is timed.
struct Prepared {
    route: Route,
    header: String,
    body: Vec<u8>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = SigningKey::from_bytes(&[7; 32]);
    let device = DeviceId::from_bytes([0x11; 16]);
    let store = MemoryStore::new();
    let relay = Relay::new(&store, FixedClock, Format, Verifier::new(Environment::Production, HOST)?);
    let genesis = entry(&key, device, LogHead { len: 0, hash: [0; 32] }, Some(key.verifying_key().to_bytes()), 0);
    let mut head = run(relay.create(VAULT, &genesis)).ok_or("create did not finish")??;
    let mut counter = 0u64;
    let mut prepare = |endpoint: Endpoint, body: Vec<u8>| -> Result<Prepared, Box<dyn std::error::Error>> {
        counter += 1;
        let route = Route::new(VAULT, endpoint);
        let request = Request { environment: Environment::Production, host: HOST, route: &route, body_hash: body_hash(&body) };
        let header = sign(&key, device, &request, NOW, counter)?.header_value();
        Ok(Prepared { route, header, body })
    };
    let batch = |head: &mut LogHead, count: usize| {
        let entries: Vec<Vec<u8>> = (0..count)
            .map(|_| {
                let e = entry(&key, device, *head, None, ENTRY_PAYLOAD);
                *head = LogHead { len: head.len + 1, hash: *blake3::hash(&e).as_bytes() };
                e
            })
            .collect();
        frame::join(entries.iter().map(Vec::as_slice))
    };

    let mut timed: Vec<(&str, Vec<Prepared>)> = Vec::new();
    let singles: Vec<Vec<u8>> = (0..2_000).map(|_| batch(&mut head, 1)).collect();
    let batches: Vec<Vec<u8>> = (0..100).map(|_| batch(&mut head, MAX_BATCH)).collect();
    timed.push(("append, 1 entry of 4 KiB", singles.into_iter().map(|b| prepare(Endpoint::Append, b)).collect::<Result<_, _>>()?));
    timed.push(("append, 32 entries of 4 KiB", batches.into_iter().map(|b| prepare(Endpoint::Append, b)).collect::<Result<_, _>>()?));
    timed.push(("read, one page", (0..1_000).map(|i| prepare(Endpoint::Read { after: i }, Vec::new())).collect::<Result<_, _>>()?));
    timed.push(("publish head, 200 bytes", (0..2_000).map(|_| prepare(Endpoint::PublishHead, vec![0x33; 200])).collect::<Result<_, _>>()?));

    for (name, requests) in &timed {
        let start = Instant::now();
        for request in requests {
            let reply = run(relay.handle(&request.route, &request.header, black_box(&request.body))).ok_or("request did not finish")?;
            black_box(reply?);
        }
        let per = start.elapsed().as_nanos() as f64 / requests.len() as f64;
        println!("{name:<32} {per:>12.0} ns");
    }
    Ok(())
}
