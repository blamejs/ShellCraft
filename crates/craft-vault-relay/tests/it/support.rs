//! A test entry format, a controllable clock, a store that yields at every call and can fail or
//! stall, a poller for futures, and devices that sign requests.

use std::cell::Cell;
use std::future::Future;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, Waker};

use craft_vault_relay::{
    AppendBatch, Clock, Commit, CounterStamp, DeviceId, DeviceRecord, EntryFormat, EntryView, Environment, ItemId, LogHead, MemoryStore, RelayStore,
    Request, Route, StoreError, VaultId, VaultState, Verifier, body_hash, sign,
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

pub const HOST: &str = "vault.example";
pub const START: u64 = 1_800_000_000;

/// Entries in a test format: vault, position, previous hash, device, an add flag with the added
/// device and key, a payload, and an Ed25519 signature over everything before it. The hash is the
/// BLAKE3 hash of the whole entry.
pub struct TestFormat;

const FIXED: usize = 16 + 8 + 32 + 16 + 1;

impl EntryFormat for TestFormat {
    fn read(&self, entry: &[u8]) -> Option<EntryView> {
        let signed = entry.len().checked_sub(64)?;
        let fields = entry.get(..signed)?;
        let (vault, rest) = fields.split_first_chunk::<16>()?;
        let (position, rest) = rest.split_first_chunk::<8>()?;
        let (previous, rest) = rest.split_first_chunk::<32>()?;
        let (device, rest) = rest.split_first_chunk::<16>()?;
        let (flag, rest) = rest.split_first()?;
        let added = match flag {
            0 => None,
            1 => {
                let (id, rest) = rest.split_first_chunk::<16>()?;
                let (key, _) = rest.split_first_chunk::<32>()?;
                Some((DeviceId::from_bytes(*id), *key))
            }
            _ => return None,
        };
        Some(EntryView {
            vault: VaultId::from_bytes(*vault),
            position: u64::from_be_bytes(*position),
            previous: *previous,
            hash: *blake3::hash(entry).as_bytes(),
            device: DeviceId::from_bytes(*device),
            added,
        })
    }

    fn signed_by(&self, entry: &[u8], key: &VerifyingKey) -> bool {
        let Some(split) = entry.len().checked_sub(64) else { return false };
        let (fields, signature) = entry.split_at(split);
        let Ok(signature) = <[u8; 64]>::try_from(signature) else { return false };
        key.verify_strict(fields, &Signature::from_bytes(&signature)).is_ok()
    }
}

/// An entry in the test format, signed with `key`.
pub fn entry(vault: VaultId, head: LogHead, device: DeviceId, key: &SigningKey, added: Option<(DeviceId, [u8; 32])>, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FIXED + 48 + payload.len() + 64);
    out.extend_from_slice(vault.as_bytes());
    out.extend_from_slice(&head.len.to_be_bytes());
    out.extend_from_slice(&head.hash);
    out.extend_from_slice(device.as_bytes());
    match added {
        None => out.push(0),
        Some((id, key)) => {
            out.push(1);
            out.extend_from_slice(id.as_bytes());
            out.extend_from_slice(&key);
        }
    }
    out.extend_from_slice(payload);
    let signature = key.sign(&out).to_bytes();
    out.extend_from_slice(&signature);
    out
}

/// The head after `entry`, which follows `head`.
pub fn after(head: LogHead, entry: &[u8]) -> LogHead {
    LogHead { len: head.len + 1, hash: *blake3::hash(entry).as_bytes() }
}

/// The head before a vault's first entry.
pub const EMPTY: LogHead = LogHead { len: 0, hash: [0; 32] };

/// A clock the test sets.
#[derive(Default)]
pub struct TestClock(pub Cell<u64>);

impl TestClock {
    pub fn at(now: u64) -> Self {
        Self(Cell::new(now))
    }
}

impl Clock for TestClock {
    fn now(&self) -> u64 {
        self.0.get()
    }
}

/// A device with its key and the counter of its last request.
pub struct Device {
    pub id: DeviceId,
    pub key: SigningKey,
    counter: Cell<u64>,
}

impl Device {
    pub fn new(seed: u8) -> Self {
        Self { id: DeviceId::from_bytes([seed; 16]), key: SigningKey::from_bytes(&[seed; 32]), counter: Cell::new(0) }
    }

    /// What a device add of this device carries.
    pub fn enrollment(&self) -> (DeviceId, [u8; 32]) {
        (self.id, self.key.verifying_key().to_bytes())
    }

    /// The authorization header of the device's next request, signed at `time`.
    pub fn sign(&self, route: &Route, body: &[u8], time: u64) -> String {
        self.counter.set(self.counter.get() + 1);
        let request = Request { environment: Environment::Staging, host: HOST, route, body_hash: body_hash(body) };
        sign(&self.key, self.id, &request, time, self.counter.get()).unwrap().header_value()
    }

    /// An entry signed by this device after `head`.
    pub fn entry(&self, vault: VaultId, head: LogHead, added: Option<(DeviceId, [u8; 32])>, payload: &[u8]) -> Vec<u8> {
        entry(vault, head, self.id, &self.key, added, payload)
    }
}

pub fn verifier() -> Verifier {
    Verifier::new(Environment::Staging, HOST).unwrap()
}

/// A future that is pending once before it is ready, so that a poller can run another future in
/// between.
struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// A [`MemoryStore`] that yields before every call, so that requests interleave at every await, and
/// that fails, stalls or loses the reply of the next call when told to.
#[derive(Default)]
pub struct TestStore {
    pub inner: MemoryStore,
    /// The next call fails before it changes anything.
    pub fail_next: Cell<bool>,
    /// The next append fails before it is stored.
    pub fail_next_append: Cell<bool>,
    /// The next append is stored, and then its call fails.
    pub fail_after_next_append: Cell<bool>,
    /// The next append waits, before it is stored, until `release` is set.
    pub stall_next_append: Cell<bool>,
    pub release: Cell<bool>,
    /// How many appends are waiting.
    pub stalled: Cell<usize>,
}

impl TestStore {
    async fn enter(&self) -> Result<(), StoreError> {
        YieldOnce(false).await;
        if self.fail_next.replace(false) { Err(StoreError) } else { Ok(()) }
    }

    pub fn head(&self, vault: VaultId) -> Option<LogHead> {
        block_on(self.inner.state(vault)).unwrap().map(|state| state.head)
    }

    pub fn all_entries(&self, vault: VaultId) -> Vec<Vec<u8>> {
        block_on(self.inner.entries(vault, 0, usize::MAX, usize::MAX)).unwrap()
    }
}

/// Counts one waiting append for as long as it lives, so an append that is released and one that
/// is dropped while it waits both leave the count.
struct Waiting<'a>(&'a Cell<usize>);

impl<'a> Waiting<'a> {
    fn new(count: &'a Cell<usize>) -> Self {
        count.set(count.get() + 1);
        Self(count)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

impl RelayStore for TestStore {
    async fn create(&self, vault: VaultId, genesis: &[u8], head: LogHead, device: DeviceRecord) -> Result<bool, StoreError> {
        self.enter().await?;
        self.inner.create(vault, genesis, head, device).await
    }

    async fn state(&self, vault: VaultId) -> Result<Option<VaultState>, StoreError> {
        self.enter().await?;
        self.inner.state(vault).await
    }

    async fn append(&self, vault: VaultId, batch: &AppendBatch<'_>) -> Result<Commit, StoreError> {
        self.enter().await?;
        if self.stall_next_append.replace(false) {
            let _waiting = Waiting::new(&self.stalled);
            std::future::poll_fn(|_| if self.release.get() { Poll::Ready(()) } else { Poll::Pending }).await;
        }
        if self.fail_next_append.replace(false) {
            return Err(StoreError);
        }
        let commit = self.inner.append(vault, batch).await;
        if self.fail_after_next_append.replace(false) { Err(StoreError) } else { commit }
    }

    async fn stamp(&self, vault: VaultId, counter: CounterStamp) -> Result<Commit, StoreError> {
        self.enter().await?;
        self.inner.stamp(vault, counter).await
    }

    async fn entries(&self, vault: VaultId, from: u64, max_entries: usize, max_bytes: usize) -> Result<Vec<Vec<u8>>, StoreError> {
        self.enter().await?;
        self.inner.entries(vault, from, max_entries, max_bytes).await
    }

    async fn put_head(&self, vault: VaultId, counter: CounterStamp, head: &[u8]) -> Result<Commit, StoreError> {
        self.enter().await?;
        self.inner.put_head(vault, counter, head).await
    }

    async fn heads(&self, vault: VaultId) -> Result<Vec<(DeviceId, Vec<u8>)>, StoreError> {
        self.enter().await?;
        self.inner.heads(vault).await
    }

    async fn put_wraps(&self, vault: VaultId, item: ItemId, counter: CounterStamp, wraps: &[u8]) -> Result<Commit, StoreError> {
        self.enter().await?;
        self.inner.put_wraps(vault, item, counter, wraps).await
    }

    async fn wraps(&self, vault: VaultId, item: ItemId) -> Result<Option<Vec<u8>>, StoreError> {
        self.enter().await?;
        self.inner.wraps(vault, item).await
    }
}

/// Polls `future` once.
pub fn poll<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

/// Runs `future` to its end on this thread.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    for _ in 0..1_000 {
        if let Poll::Ready(output) = poll(future.as_mut()) {
            return output;
        }
    }
    panic!("the future did not finish");
}

/// Runs two futures to their ends, polling the first where `schedule` has a 0 bit and the second
/// where it has a 1, lowest bit first, then alternating once the schedule's bits run out.
pub fn interleave<A: Future, B: Future>(a: A, b: B, schedule: u32) -> (A::Output, B::Output) {
    let (mut a, mut b) = (pin!(a), pin!(b));
    let (mut out_a, mut out_b) = (None, None);
    for step in 0..1_000u32 {
        let pick_b = if step < 32 { schedule >> step & 1 == 1 } else { step % 2 == 1 };
        if (pick_b && out_b.is_none()) || out_a.is_some() {
            if let Poll::Ready(v) = poll(b.as_mut()) {
                out_b = Some(v);
            }
        } else if let Poll::Ready(v) = poll(a.as_mut()) {
            out_a = Some(v);
        }
        if let (Some(_), Some(_)) = (&out_a, &out_b) {
            break;
        }
    }
    (out_a.expect("first future finished"), out_b.expect("second future finished"))
}
