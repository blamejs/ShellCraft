use std::pin::pin;
use std::slice;
use std::task::Poll;

use craft_vault_relay::auth::{MAX_BODY_LEN, MAX_SKEW_SECS};
use craft_vault_relay::frame;
use craft_vault_relay::relay::{MAX_BATCH, MAX_HEAD_LEN, MAX_READ_BYTES, MAX_READ_ENTRIES, MAX_WRAPS_LEN};
use craft_vault_relay::store::MAX_DEVICES;
use craft_vault_relay::{
    AuthError, Endpoint, EntryFault, Environment, ItemId, LogHead, ObjectHash, Relay, RelayError, RelayStore, Reply, Request, Route, VaultId,
    body_hash, sign,
};
use ed25519_dalek::{SigningKey, VerifyingKey};

use crate::support::{Device, EMPTY, HOST, START, TestClock, TestFormat, TestStore, after, block_on, interleave, poll, verifier};

const VAULT: VaultId = VaultId::from_bytes([0xa7; 16]);

type TestRelay<'a> = Relay<&'a TestStore, &'a TestClock, TestFormat>;

fn relay<'a>(store: &'a TestStore, clock: &'a TestClock) -> TestRelay<'a> {
    Relay::new(store, clock, TestFormat, verifier())
}

/// Creates the vault with `first` as its first device and returns its head.
fn create(relay: &TestRelay<'_>, first: &Device) -> LogHead {
    let genesis = first.entry(VAULT, EMPTY, Some(first.enrollment()), b"");
    block_on(relay.create(VAULT, &genesis)).unwrap()
}

/// Sends `body` to `endpoint` as `device`, at the relay's time.
async fn send(relay: &TestRelay<'_>, device: &Device, endpoint: Endpoint, body: &[u8]) -> Result<Reply, RelayError> {
    let route = Route::new(VAULT, endpoint);
    let header = device.sign(&route, body, relay.clock().0.get());
    relay.handle(&route, &header, body).await
}

/// Appends `entries` as `device`.
fn append(relay: &TestRelay<'_>, device: &Device, entries: &[Vec<u8>]) -> Result<Reply, RelayError> {
    block_on(send(relay, device, Endpoint::Append, &frame::join(entries.iter().map(Vec::as_slice))))
}

/// Enrolls `new` through an entry signed by `by`, and returns the new head.
fn enroll(relay: &TestRelay<'_>, by: &Device, head: LogHead, new: &Device) -> LogHead {
    let add = by.entry(VAULT, head, Some(new.enrollment()), b"");
    assert_eq!(append(relay, by, slice::from_ref(&add)), Ok(Reply::Appended(after(head, &add))));
    after(head, &add)
}

/// Every entry names the one stored before it.
fn assert_one_chain(store: &TestStore) {
    let mut head = EMPTY;
    for entry in store.all_entries(VAULT) {
        assert_eq!(&entry[16 + 8..16 + 8 + 32], &head.hash);
        head = after(head, &entry);
    }
    assert_eq!(store.head(VAULT), Some(head));
}

#[test]
fn entries_append_and_read_back_in_order() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    let mut head = create(&relay, &first);
    let mut sent = store.all_entries(VAULT);
    for batch in [1, 3, MAX_BATCH] {
        let entries: Vec<Vec<u8>> = (0..batch)
            .scan(head, |h, i| {
                let entry = first.entry(VAULT, *h, None, &[i as u8; 40]);
                *h = after(*h, &entry);
                Some(entry)
            })
            .collect();
        let Ok(Reply::Appended(new)) = append(&relay, &first, &entries) else { panic!("append refused") };
        assert!(new.len > head.len);
        head = new;
        sent.extend(entries);
    }
    let reply = block_on(send(&relay, &first, Endpoint::Read { after: 0 }, b"")).unwrap();
    let body = reply.body();
    assert_eq!(frame::split(&body, usize::MAX).unwrap(), sent.iter().map(Vec::as_slice).collect::<Vec<_>>());
    let Reply::Entries(tail) = block_on(send(&relay, &first, Endpoint::Read { after: 2 }, b"")).unwrap() else { panic!() };
    assert_eq!(tail, sent[2..]);
    let none = block_on(send(&relay, &first, Endpoint::Read { after: head.len }, b"")).unwrap();
    assert_eq!(none, Reply::Entries(Vec::new()));
    assert_eq!(frame::split(&none.body(), usize::MAX), Ok(Vec::new()));
    assert_one_chain(&store);
}

#[test]
fn a_batch_over_the_limit_is_refused() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    let mut head = create(&relay, &first);
    let entries: Vec<Vec<u8>> = (0..=MAX_BATCH)
        .map(|_| {
            let entry = first.entry(VAULT, head, None, b"x");
            head = after(head, &entry);
            entry
        })
        .collect();
    assert_eq!(append(&relay, &first, &entries), Err(RelayError::BadBody));
    assert_eq!(append(&relay, &first, &[]), Err(RelayError::BadBody));
    assert_eq!(store.all_entries(VAULT).len(), 1);
}

#[test]
fn two_appends_racing_across_awaits_never_fork_the_chain() {
    let (first, second) = (Device::new(1), Device::new(2));
    for schedule in 0..1u32 << 10 {
        let (store, clock) = (TestStore::default(), TestClock::at(START));
        let relay = relay(&store, &clock);
        let head = enroll(&relay, &first, create(&relay, &first), &second);
        let a = first.entry(VAULT, head, None, b"from the first device");
        let b = second.entry(VAULT, head, None, b"from the second device");
        let body_a = frame::join([a.as_slice()]);
        let body_b = frame::join([b.as_slice()]);
        let (got_a, got_b) = interleave(send(&relay, &first, Endpoint::Append, &body_a), send(&relay, &second, Endpoint::Append, &body_b), schedule);
        let (winner, loser) = match (&got_a, &got_b) {
            (Ok(_), Err(_)) => (&a, got_b),
            (Err(_), Ok(_)) => (&b, got_a),
            _ => panic!("schedule {schedule:#b}: exactly one append must win: {got_a:?} {got_b:?}"),
        };
        assert_eq!(loser, Err(RelayError::NotHead(after(head, winner))), "schedule {schedule:#b}");
        assert_eq!(store.all_entries(VAULT).len(), 3, "schedule {schedule:#b}");
        assert_one_chain(&store);
    }
}

#[test]
fn an_append_after_a_stale_head_is_refused_with_the_current_head() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    let genesis_head = create(&relay, &first);
    let one = first.entry(VAULT, genesis_head, None, b"one");
    append(&relay, &first, slice::from_ref(&one)).unwrap();
    let stale = first.entry(VAULT, genesis_head, None, b"two");
    assert_eq!(append(&relay, &first, &[stale]), Err(RelayError::NotHead(after(genesis_head, &one))));
    assert_eq!(RelayError::NotHead(genesis_head).status(), 409);
}

#[test]
fn an_append_that_waits_late_or_never_holds_nothing() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let (first, second) = (Device::new(1), Device::new(2));
    let head = enroll(&relay, &first, create(&relay, &first), &second);
    let late = frame::join([first.entry(VAULT, head, None, b"late").as_slice()]);
    store.stall_next_append.set(true);
    let mut waiting = pin!(send(&relay, &first, Endpoint::Append, &late));
    for _ in 0..10 {
        assert!(poll(waiting.as_mut()).is_pending());
    }
    assert_eq!(store.stalled.get(), 1);
    // Another device appends while the first append waits on the store.
    let other = second.entry(VAULT, head, None, b"meanwhile");
    assert_eq!(append(&relay, &second, slice::from_ref(&other)), Ok(Reply::Appended(after(head, &other))));
    store.release.set(true);
    let Poll::Ready(result) = poll(waiting.as_mut()) else { panic!("the released append did not finish") };
    assert_eq!(result, Err(RelayError::NotHead(after(head, &other))));

    // An append that never comes back changes nothing, and the vault goes on.
    let head = after(head, &other);
    store.release.set(false);
    store.stall_next_append.set(true);
    let never = frame::join([first.entry(VAULT, head, None, b"never").as_slice()]);
    {
        let mut never = pin!(send(&relay, &first, Endpoint::Append, &never));
        for _ in 0..10 {
            assert!(poll(never.as_mut()).is_pending());
        }
        assert_eq!(store.stalled.get(), 1);
    }
    // Dropping the waiting append leaves nothing counted as waiting.
    assert_eq!(store.stalled.get(), 0);
    assert_eq!(store.head(VAULT), Some(head));
    let next = second.entry(VAULT, head, None, b"next");
    assert_eq!(append(&relay, &second, slice::from_ref(&next)), Ok(Reply::Appended(after(head, &next))));
}

#[test]
fn a_failed_store_call_changes_nothing_and_a_lost_reply_is_told_apart() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    let head = create(&relay, &first);
    let entry = first.entry(VAULT, head, None, b"entry");
    store.fail_next.set(true);
    let failed = append(&relay, &first, slice::from_ref(&entry));
    assert!(matches!(failed, Err(RelayError::Store(_))));
    assert_eq!(failed.unwrap_err().status(), 503);
    assert_eq!(store.head(VAULT), Some(head));
    // The append fails in the store before it is stored: its counter is not stored either, so the
    // same signed request sent again is carried out.
    let route = Route::new(VAULT, Endpoint::Append);
    let body = frame::join([entry.as_slice()]);
    let header = first.sign(&route, &body, START);
    store.fail_next_append.set(true);
    assert!(matches!(block_on(relay.handle(&route, &header, &body)), Err(RelayError::Store(_))));
    assert_eq!(store.head(VAULT), Some(head));
    let head = after(head, &entry);
    assert_eq!(block_on(relay.handle(&route, &header, &body)), Ok(Reply::Appended(head)));
    // The append is stored but its reply is lost; sent again, it is refused with a head that is
    // the entry itself, so the device knows it landed.
    let entry = first.entry(VAULT, head, None, b"lost reply");
    store.fail_after_next_append.set(true);
    assert!(matches!(append(&relay, &first, slice::from_ref(&entry)), Err(RelayError::Store(_))));
    assert_eq!(append(&relay, &first, slice::from_ref(&entry)), Err(RelayError::NotHead(after(head, &entry))));
    assert_one_chain(&store);
}

#[test]
fn a_replayed_request_is_refused_by_a_new_relay_over_the_same_store() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let first = Device::new(1);
    let head = create(&relay(&store, &clock), &first);
    let route = Route::new(VAULT, Endpoint::Append);
    let body = frame::join([first.entry(VAULT, head, None, b"once").as_slice()]);
    let header = first.sign(&route, &body, START);
    assert!(block_on(relay(&store, &clock).handle(&route, &header, &body)).is_ok());
    // The relay holds nothing between requests: a relay started after an eviction reads the
    // counter from the store.
    assert_eq!(block_on(relay(&store, &clock).handle(&route, &header, &body)), Err(RelayError::Auth(AuthError::Replayed { counter: 1, last: 1 })));
    // A read stores its counter too.
    let read = Route::new(VAULT, Endpoint::Heads);
    let header = first.sign(&read, b"", START);
    assert!(block_on(relay(&store, &clock).handle(&read, &header, b"")).is_ok());
    assert_eq!(block_on(relay(&store, &clock).handle(&read, &header, b"")), Err(RelayError::Auth(AuthError::Replayed { counter: 2, last: 2 })));
}

#[test]
fn a_request_that_lands_after_one_with_an_equal_or_higher_counter_is_refused() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    create(&relay, &first);
    let route = Route::new(VAULT, Endpoint::Devices);
    let lower = first.sign(&route, b"", START);
    let higher = first.sign(&route, b"", START);
    // Both read the stored counter before either stores its own; the higher one stores first.
    let (got_lower, got_higher) = interleave(relay.handle(&route, &lower, b""), relay.handle(&route, &higher, b""), 0b10110);
    assert!(got_higher.is_ok());
    assert_eq!(got_lower, Err(RelayError::Auth(AuthError::Replayed { counter: 1, last: 2 })));
    // A request replayed while the original is in flight is carried out once.
    let header = first.sign(&route, b"", START);
    let (replay, original) = interleave(relay.handle(&route, &header, b""), relay.handle(&route, &header, b""), 0b10110);
    assert!(original.is_ok());
    assert_eq!(replay, Err(RelayError::Auth(AuthError::Replayed { counter: 3, last: 3 })));
    // An append that lands after a higher counter is refused and appends nothing.
    let head = store.head(VAULT).unwrap();
    let append_route = Route::new(VAULT, Endpoint::Append);
    let body = frame::join([first.entry(VAULT, head, None, b"late").as_slice()]);
    let lower = first.sign(&append_route, &body, START);
    let higher = first.sign(&route, b"", START);
    let (got_lower, got_higher) = interleave(relay.handle(&append_route, &lower, &body), relay.handle(&route, &higher, b""), 0b10110);
    assert!(got_higher.is_ok());
    assert_eq!(got_lower, Err(RelayError::Auth(AuthError::Replayed { counter: 4, last: 5 })));
    assert_eq!(store.head(VAULT), Some(head));
    assert_eq!(store.all_entries(VAULT).len(), 1);
    // An append replayed while the original is in flight is refused as a replay, not as an append
    // after a stale head, although the original moved the head.
    let header = first.sign(&append_route, &body, START);
    let (replay, original) = interleave(relay.handle(&append_route, &header, &body), relay.handle(&append_route, &header, &body), 0b10110);
    assert!(original.is_ok());
    assert_eq!(replay, Err(RelayError::Auth(AuthError::Replayed { counter: 6, last: 6 })));
    assert_eq!(store.all_entries(VAULT).len(), 2);
}

#[test]
fn a_device_list_holds_a_device_enrolled_before_its_counter_was_stored() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let (first, second) = (Device::new(1), Device::new(2));
    let head = create(&relay, &first);
    let add_route = Route::new(VAULT, Endpoint::Append);
    let add = frame::join([first.entry(VAULT, head, Some(second.enrollment()), b"").as_slice()]);
    let add_header = first.sign(&add_route, &add, START);
    let list_route = Route::new(VAULT, Endpoint::Devices);
    let list_header = first.sign(&list_route, b"", START);
    // The list request reads the vault, the device add is carried out, and then the list request
    // stores its higher counter.
    let (list, added) = interleave(relay.handle(&list_route, &list_header, b""), relay.handle(&add_route, &add_header, &add), 0b011100);
    assert!(added.is_ok());
    assert_eq!(list, Ok(Reply::Devices(vec![first.enrollment(), second.enrollment()])));
}

#[test]
fn a_head_or_wraps_in_flight_twice_is_stored_once_and_a_lower_counter_never_overwrites() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    create(&relay, &first);
    let item = ItemId::from_bytes([5; 16]);
    let stored = |endpoint| match endpoint {
        Endpoint::PublishHead => block_on(store.inner.heads(VAULT)).unwrap().into_iter().map(|(_, head)| head).next(),
        _ => block_on(store.inner.wraps(VAULT, item)).unwrap(),
    };
    for (round, endpoint) in [Endpoint::PublishHead, Endpoint::PutWrap(item)].into_iter().enumerate() {
        let base = 3 * round as u64;
        let route = Route::new(VAULT, endpoint);
        // A request replayed while the original is in flight is carried out once.
        let header = first.sign(&route, b"once", START);
        let (replay, original) = interleave(relay.handle(&route, &header, b"once"), relay.handle(&route, &header, b"once"), 0b10110);
        assert_eq!(original, Ok(Reply::Stored), "{endpoint:?}");
        assert_eq!(replay, Err(RelayError::Auth(AuthError::Replayed { counter: base + 1, last: base + 1 })), "{endpoint:?}");
        // Both read the stored counter before either stores its own; the higher one stores first,
        // and the lower one does not replace what it stored.
        let lower = first.sign(&route, b"older", START);
        let higher = first.sign(&route, b"newer", START);
        let (got_lower, got_higher) = interleave(relay.handle(&route, &lower, b"older"), relay.handle(&route, &higher, b"newer"), 0b10110);
        assert_eq!(got_higher, Ok(Reply::Stored), "{endpoint:?}");
        assert_eq!(got_lower, Err(RelayError::Auth(AuthError::Replayed { counter: base + 2, last: base + 3 })), "{endpoint:?}");
        assert_eq!(stored(endpoint), Some(b"newer".to_vec()), "{endpoint:?}");
    }
}

#[test]
fn a_request_outside_the_allowed_skew_is_refused_until_the_clock_comes_back() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    create(&relay, &first);
    let route = Route::new(VAULT, Endpoint::Heads);
    let header = first.sign(&route, b"", START);
    clock.0.set(START + 301);
    assert!(matches!(block_on(relay.handle(&route, &header, b"")), Err(RelayError::Auth(AuthError::Stale { .. }))));
    clock.0.set(START + 299);
    assert!(block_on(relay.handle(&route, &header, b"")).is_ok());
}

#[test]
fn only_enrolled_devices_are_served_and_a_missing_vault_looks_the_same() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let (first, second, stranger) = (Device::new(1), Device::new(2), Device::new(3));
    let head = create(&relay, &first);
    assert_eq!(block_on(send(&relay, &second, Endpoint::Devices, b"")), Err(RelayError::UnknownDevice));
    let elsewhere = Route::new(VaultId::from_bytes([0xa8; 16]), Endpoint::Devices);
    let header = first.sign(&elsewhere, b"", START);
    assert_eq!(block_on(relay.handle(&elsewhere, &header, b"")), Err(RelayError::UnknownDevice));
    assert_eq!(RelayError::UnknownDevice.status(), 401);

    enroll(&relay, &first, head, &second);
    let Reply::Devices(devices) = block_on(send(&relay, &second, Endpoint::Devices, b"")).unwrap() else { panic!() };
    assert_eq!(devices, vec![first.enrollment(), second.enrollment()]);
    assert_eq!(block_on(send(&relay, &stranger, Endpoint::Devices, b"")), Err(RelayError::UnknownDevice));
}

#[test]
fn a_request_its_device_did_not_sign_learns_nothing_about_enrollment() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let (first, stranger) = (Device::new(1), Device::new(3));
    create(&relay, &first);
    let forger = SigningKey::from_bytes(&[9; 32]);
    let elsewhere = VaultId::from_bytes([0xa8; 16]);
    let large = vec![0; MAX_BODY_LEN + 1];
    let bodies: [&[u8]; 3] = [b"", b"sealed", &large];
    let times = [START, START - MAX_SKEW_SECS - 1, START + MAX_SKEW_SECS + 1, 0, u64::MAX];
    for endpoint in [Endpoint::Append, Endpoint::Devices] {
        for body in bodies {
            for time in times {
                // The same forged request naming an enrolled device, a device the vault has not
                // enrolled, and an enrolled device in a vault the store does not hold.
                let answers = [(VAULT, first.id), (VAULT, stranger.id), (elsewhere, first.id)].map(|(vault, device)| {
                    let route = Route::new(vault, endpoint);
                    let request = Request { environment: Environment::Staging, host: HOST, route: &route, body_hash: body_hash(body) };
                    let header = sign(&forger, device, &request, time, 1).unwrap().header_value();
                    block_on(relay.handle(&route, &header, body))
                });
                let case = format!("{endpoint:?}, {} bytes, time {time}", body.len());
                assert_eq!(answers[0], answers[1], "{case}");
                assert_eq!(answers[0], answers[2], "{case}");
                let expected =
                    if body.len() > MAX_BODY_LEN { RelayError::Auth(AuthError::BodyTooLarge { len: body.len() }) } else { RelayError::UnknownDevice };
                assert_eq!(answers[0], Err(expected), "{case}");
            }
        }
    }
    // The device's own requests still reach the time check.
    let route = Route::new(VAULT, Endpoint::Devices);
    clock.0.set(START + MAX_SKEW_SECS + 1);
    assert!(matches!(block_on(relay.handle(&route, &first.sign(&route, b"", START), b"")), Err(RelayError::Auth(AuthError::Stale { .. }))));
}

#[test]
fn every_entry_of_a_refused_batch_leaves_the_log_as_it_was() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let (first, second, third) = (Device::new(1), Device::new(2), Device::new(3));
    let head = enroll(&relay, &first, create(&relay, &first), &second);
    let good = first.entry(VAULT, head, None, b"good");
    let next = after(head, &good);
    let mut bad_signature = first.entry(VAULT, next, None, b"bad");
    let last = bad_signature.len() - 1;
    bad_signature[last] ^= 1;
    // About half of all 32-byte strings are not points on the curve.
    let not_a_point = (0..=u8::MAX).map(|b| [b; 32]).find(|bytes| VerifyingKey::from_bytes(bytes).is_err()).unwrap();
    let bad_key = (third.id, not_a_point);
    let cases: [(&str, Vec<u8>, RelayError); 8] = [
        ("unreadable", vec![0; 10], RelayError::BadEntry { index: 1, fault: EntryFault::Unreadable }),
        (
            "other vault",
            first.entry(VaultId::from_bytes([0xa8; 16]), next, None, b""),
            RelayError::BadEntry { index: 1, fault: EntryFault::OtherVault },
        ),
        ("skips a place", first.entry(VAULT, after(next, b"gap"), None, b""), RelayError::BadEntry { index: 1, fault: EntryFault::NotNext }),
        (
            "names another device, signed by the sender",
            crate::support::entry(VAULT, next, second.id, &first.key, None, b""),
            RelayError::BadEntry { index: 1, fault: EntryFault::WrongDevice },
        ),
        ("other device", second.entry(VAULT, next, None, b""), RelayError::BadEntry { index: 1, fault: EntryFault::WrongDevice }),
        ("bad signature", bad_signature, RelayError::BadEntry { index: 1, fault: EntryFault::BadSignature }),
        (
            "enrolled twice",
            first.entry(VAULT, next, Some(second.enrollment()), b""),
            RelayError::BadEntry { index: 1, fault: EntryFault::DeviceExists },
        ),
        ("bad key", first.entry(VAULT, next, Some(bad_key), b""), RelayError::BadEntry { index: 1, fault: EntryFault::BadKey }),
    ];
    for (name, second_entry, expected) in cases {
        assert_eq!(append(&relay, &first, &[good.clone(), second_entry]), Err(expected), "{name}");
        assert_eq!(store.head(VAULT), Some(head), "{name}");
    }
}

/// Keys that decode to a point but that no device can enroll: two of small order, another
/// encoding of a key of large order, and `held` with the point of order 2 added.
fn unusable_keys(held: [u8; 32]) -> [(&'static str, [u8; 32]); 4] {
    let mut identity = [0; 32];
    identity[0] = 1;
    // A point whose y coordinate is below 19 has a second encoding, y + 2^255 - 19. Every such
    // point that is not of small order is outside the prime-order subgroup, so the subgroup check
    // refuses the second encoding.
    let (y, point) = (2..19u8)
        .find_map(|y| {
            let mut bytes = [0; 32];
            bytes[0] = y;
            VerifyingKey::from_bytes(&bytes).ok().filter(|key| !key.is_weak()).map(|key| (y, key))
        })
        .unwrap();
    let mut other_encoding = [0xff; 32];
    other_encoding[0] = 0xed + y;
    other_encoding[31] = 0x7f;
    assert_eq!(VerifyingKey::from_bytes(&other_encoding).ok().map(|key| key.to_edwards()), Some(point.to_edwards()));
    // (x, y) + (0, -1) is (-x, -y): y becomes 2^255 - 19 - y and the sign of x flips.
    let mut mixed = [0; 32];
    let mut borrow = 0u16;
    for (i, byte) in mixed.iter_mut().enumerate() {
        let p: u16 = match i {
            0 => 0xed,
            31 => 0x7f,
            _ => 0xff,
        };
        let y = u16::from(if i == 31 { held[i] & 0x7f } else { held[i] });
        let diff = p + 0x100 - y - borrow;
        *byte = (diff & 0xff) as u8;
        borrow = u16::from(diff < 0x100);
    }
    mixed[31] |= !held[31] & 0x80;
    let (held_point, mixed_point) = (VerifyingKey::from_bytes(&held).unwrap().to_edwards(), VerifyingKey::from_bytes(&mixed).unwrap().to_edwards());
    assert!(mixed_point != held_point && mixed_point.mul_by_cofactor() == held_point.mul_by_cofactor());
    assert!(!VerifyingKey::from_bytes(&mixed).unwrap().is_weak());
    [("the identity", identity), ("of order 4", [0; 32]), ("a second encoding", other_encoding), ("a held key plus a point of order 2", mixed)]
}

#[test]
fn a_device_add_needs_a_valid_key_that_no_device_holds() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let (first, second, third) = (Device::new(1), Device::new(2), Device::new(3));
    let head = enroll(&relay, &first, create(&relay, &first), &second);
    let fault = |fault| Err(RelayError::BadEntry { index: 0, fault });
    for (name, key) in unusable_keys(second.enrollment().1) {
        let add = first.entry(VAULT, head, Some((third.id, key)), b"");
        assert_eq!(append(&relay, &first, &[add]), fault(EntryFault::BadKey), "{name}");
    }
    for (name, key) in [("the sender's key", first.enrollment().1), ("another device's key", second.enrollment().1)] {
        let add = first.entry(VAULT, head, Some((third.id, key)), b"");
        assert_eq!(append(&relay, &first, &[add]), fault(EntryFault::KeyInUse), "{name}");
    }
    // Two adds of one key in one batch.
    let key = third.enrollment().1;
    let one = first.entry(VAULT, head, Some((third.id, key)), b"");
    let two = first.entry(VAULT, after(head, &one), Some((Device::new(4).id, key)), b"");
    assert_eq!(append(&relay, &first, &[one, two]), Err(RelayError::BadEntry { index: 1, fault: EntryFault::KeyInUse }));
    assert_eq!(store.head(VAULT), Some(head));
    // A vault's first device is held to the same rule.
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = crate::relay::relay(&store, &clock);
    for (name, key) in unusable_keys(second.enrollment().1) {
        let genesis = first.entry(VAULT, EMPTY, Some((first.id, key)), b"");
        assert_eq!(block_on(relay.create(VAULT, &genesis)), Err(RelayError::BadEntry { index: 0, fault: EntryFault::BadKey }), "{name}");
    }
    assert_eq!(store.head(VAULT), None);
}

#[test]
fn a_read_holds_at_most_the_entry_limit() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    let mut head = create(&relay, &first);
    // More entries than one read returns: 32 full batches after the first entry.
    for _ in 0..32 {
        let entries: Vec<Vec<u8>> = (0..MAX_BATCH)
            .map(|_| {
                let entry = first.entry(VAULT, head, None, b"");
                head = after(head, &entry);
                entry
            })
            .collect();
        append(&relay, &first, &entries).unwrap();
    }
    let all = store.all_entries(VAULT);
    let Reply::Entries(page) = block_on(send(&relay, &first, Endpoint::Read { after: 0 }, b"")).unwrap() else { panic!() };
    // The page stops at the entry limit, short of the whole log and far below the byte limit.
    assert_eq!(page.len(), MAX_READ_ENTRIES);
    assert!(page.len() < all.len());
    assert!(page.iter().map(Vec::len).sum::<usize>() < MAX_READ_BYTES);
    let Reply::Entries(rest) = block_on(send(&relay, &first, Endpoint::Read { after: page.len() as u64 }, b"")).unwrap() else { panic!() };
    assert_eq!([page, rest].concat(), all);
}

#[test]
fn a_vault_holds_at_most_sixteen_devices() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    let mut head = create(&relay, &first);
    for seed in 2..=MAX_DEVICES as u8 {
        head = enroll(&relay, &first, head, &Device::new(seed));
    }
    let one_more = first.entry(VAULT, head, Some(Device::new(100).enrollment()), b"");
    assert_eq!(append(&relay, &first, &[one_more]), Err(RelayError::TooManyDevices));
    // Two adds of one device in one batch are refused too.
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = crate::relay::relay(&store, &clock);
    let head = create(&relay, &first);
    let twice = first.entry(VAULT, head, Some(Device::new(2).enrollment()), b"");
    let again = first.entry(VAULT, after(head, &twice), Some(Device::new(2).enrollment()), b"");
    assert_eq!(append(&relay, &first, &[twice, again]), Err(RelayError::BadEntry { index: 1, fault: EntryFault::DeviceExists }));
}

#[test]
fn a_vault_starts_from_an_entry_its_first_device_signed_for_itself() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let (first, second) = (Device::new(1), Device::new(2));
    let fault = |fault| Err(RelayError::BadEntry { index: 0, fault });
    let cases = [
        ("not first", first.entry(VAULT, LogHead { len: 1, hash: [0; 32] }, Some(first.enrollment()), b""), fault(EntryFault::NotNext)),
        ("enrolls nobody", first.entry(VAULT, EMPTY, None, b""), fault(EntryFault::DeviceExists)),
        ("enrolls another device", first.entry(VAULT, EMPTY, Some(second.enrollment()), b""), fault(EntryFault::WrongDevice)),
        ("other vault", first.entry(VaultId::from_bytes([1; 16]), EMPTY, Some(first.enrollment()), b""), fault(EntryFault::OtherVault)),
        (
            "signed by another key",
            crate::support::entry(VAULT, EMPTY, first.id, &second.key, Some(first.enrollment()), b""),
            fault(EntryFault::BadSignature),
        ),
    ];
    for (name, genesis, expected) in cases {
        assert_eq!(block_on(relay.create(VAULT, &genesis)), expected, "{name}");
        assert_eq!(store.head(VAULT), None, "{name}");
    }
    // A first entry that a read could not send back as one record.
    let too_long = first.entry(VAULT, EMPTY, Some(first.enrollment()), &vec![0; frame::MAX_RECORD_LEN]);
    assert_eq!(block_on(relay.create(VAULT, &too_long)), Err(RelayError::BadBody));
    assert_eq!(store.head(VAULT), None);
    let genesis = first.entry(VAULT, EMPTY, Some(first.enrollment()), b"");
    assert!(block_on(relay.create(VAULT, &genesis)).is_ok());
    assert_eq!(block_on(relay.create(VAULT, &genesis)), Err(RelayError::Exists));
}

#[test]
fn heads_and_wraps_are_kept_per_device_and_per_item() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let (first, second) = (Device::new(1), Device::new(2));
    enroll(&relay, &first, create(&relay, &first), &second);
    for (device, head) in [(&first, b"first, old".as_slice()), (&first, b"first, new"), (&second, b"second")] {
        assert_eq!(block_on(send(&relay, device, Endpoint::PublishHead, head)), Ok(Reply::Stored));
    }
    assert_eq!(
        block_on(send(&relay, &second, Endpoint::Heads, b"")),
        Ok(Reply::Heads(vec![(first.id, b"first, new".to_vec()), (second.id, b"second".to_vec())]))
    );
    for bad in [&b""[..], &[0; MAX_HEAD_LEN + 1]] {
        assert_eq!(block_on(send(&relay, &first, Endpoint::PublishHead, bad)), Err(RelayError::BadBody));
    }

    let (item, other) = (ItemId::from_bytes([5; 16]), ItemId::from_bytes([6; 16]));
    assert_eq!(block_on(send(&relay, &first, Endpoint::PutWrap(item), b"wraps 1")), Ok(Reply::Stored));
    assert_eq!(block_on(send(&relay, &second, Endpoint::PutWrap(item), b"wraps 2")), Ok(Reply::Stored));
    assert_eq!(block_on(send(&relay, &first, Endpoint::GetWrap(item), b"")), Ok(Reply::Wraps(b"wraps 2".to_vec())));
    let missing = block_on(send(&relay, &first, Endpoint::GetWrap(other), b""));
    assert_eq!(missing, Err(RelayError::NotFound));
    assert_eq!(missing.unwrap_err().status(), 404);

    for bad in [&b""[..], &vec![1; MAX_WRAPS_LEN + 1]] {
        assert_eq!(block_on(send(&relay, &first, Endpoint::PutWrap(item), bad)), Err(RelayError::BadBody));
    }
    assert_eq!(block_on(send(&relay, &first, Endpoint::GetWrap(item), b"")), Ok(Reply::Wraps(b"wraps 2".to_vec())));
    let largest = vec![2; MAX_WRAPS_LEN];
    assert_eq!(block_on(send(&relay, &first, Endpoint::PutWrap(item), &largest)), Ok(Reply::Stored));
    assert_eq!(block_on(send(&relay, &second, Endpoint::GetWrap(item), b"")), Ok(Reply::Wraps(largest)));
}

#[test]
fn a_read_of_wraps_that_finds_none_stores_its_counter() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    create(&relay, &first);
    let route = Route::new(VAULT, Endpoint::GetWrap(ItemId::from_bytes([6; 16])));
    let header = first.sign(&route, b"", START);
    assert_eq!(block_on(relay.handle(&route, &header, b"")), Err(RelayError::NotFound));
    assert_eq!(block_on(relay.handle(&route, &header, b"")), Err(RelayError::Auth(AuthError::Replayed { counter: 1, last: 1 })));
}

#[test]
fn reads_take_no_body_and_objects_are_not_served() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    create(&relay, &first);
    for endpoint in [Endpoint::Read { after: 0 }, Endpoint::Heads, Endpoint::Devices, Endpoint::GetWrap(ItemId::from_bytes([5; 16]))] {
        assert_eq!(block_on(send(&relay, &first, endpoint, b"body")), Err(RelayError::BadBody), "{endpoint:?}");
    }
    let hash = ObjectHash::of(b"sealed");
    for endpoint in [Endpoint::PutObject(hash), Endpoint::GetObject(hash)] {
        let refused = block_on(send(&relay, &first, endpoint, b"sealed"));
        assert_eq!(refused, Err(RelayError::NotServed));
    }
}

#[test]
fn a_read_returns_pages_that_cover_the_log() {
    let (store, clock) = (TestStore::default(), TestClock::at(START));
    let relay = relay(&store, &clock);
    let first = Device::new(1);
    let mut head = create(&relay, &first);
    for _ in 0..2 {
        let entries: Vec<Vec<u8>> = (0..10)
            .map(|i| {
                let entry = first.entry(VAULT, head, None, &[i; 60_000]);
                head = after(head, &entry);
                entry
            })
            .collect();
        append(&relay, &first, &entries).unwrap();
    }
    let all = store.all_entries(VAULT);
    let mut read = Vec::new();
    let mut pages = 0;
    loop {
        let Reply::Entries(page) = block_on(send(&relay, &first, Endpoint::Read { after: read.len() as u64 }, b"")).unwrap() else { panic!() };
        if page.is_empty() {
            break;
        }
        assert!(page.len() == 1 || page.iter().map(Vec::len).sum::<usize>() <= MAX_READ_BYTES);
        // Each page continues the log where the last one stopped, so a repeated page fails here.
        assert_eq!(all.get(read.len()..read.len() + page.len()), Some(page.as_slice()), "page {pages}");
        read.extend(page);
        pages += 1;
    }
    assert!(pages > 1);
    assert_eq!(read, all);
}
