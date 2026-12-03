# craft-queue

Bounded queues that hand items from one thread to another without locks, and without allocating
after they are built.

- `Ring::new(capacity)` builds a ring with one producer (`single_producer`) or several
  (`multi_producer`) and one consumer. `try_send` and `try_recv` return at once.
- A send to a full ring follows the ring's `Policy`. Under `Reject`, `try_send` returns
  `TrySendError::Full` with the item. Under `DropNewest` or `DropOldest`, the ring drops the new item
  or its oldest item and counts the drop.
- `Coalesce::new(keys)` builds a queue over the keys `0..keys` that keeps only the latest value of
  each key.
- `Pool::new(slots)` builds a `SlotPool` of reusable slots. A filled slot is shared as `SlotRef`
  handles, which can sit on several rings at once, and the slot returns to the pool when its last
  handle is dropped.
- A `Wake` lets a waiting side continue. The queues call it; the crate holds no OS wake primitive.
- Dropping the consumer closes the queue for the producers, and dropping the last producer closes it
  for the consumer once the consumer has taken what is left.

```rust
use craft_queue::{Ring, TryRecvError, TrySendError};

let (tx, rx) = Ring::new(2)?.single_producer::<u32>();
tx.try_send(1)?;
tx.try_send(2)?;
assert_eq!(tx.try_send(3), Err(TrySendError::Full(3)));
assert_eq!(rx.try_recv(), Ok(1));
assert_eq!(tx.counts().refused, 1);
```

## Policies and counts

| Policy | A send to a full ring | Counted in |
|--------|-----------------------|------------|
| `Reject` (the default) | is refused: `try_send` returns `TrySendError::Full` with the item | `Counts::refused` |
| `DropNewest` | drops the new item and returns `Ok` | `Counts::dropped` |
| `DropOldest` | drops the oldest item, queues the new one and returns `Ok` | `Counts::dropped` |

A producer that applies backpressure keeps a refused item and stops reading its source until the
ring calls its wake. A producer that rejects reports the error. A coalescing queue never refuses a
send: a value for a key that already has a value waiting replaces it, and `Counts::replaced` counts
the replaced values. `counts()` on either side of a queue reads its counts.

## Wakes

`Ring::wake_consumer`, `Ring::wake_producer`, `Coalesce::wake_consumer` and `Pool::wake` give a
queue the `Wake` of a side that waits:

- After `try_recv` found a ring or a coalescing queue empty, the next send calls the consumer's
  wake, and so does the drop of the last producer.
- After `try_send` found a ring full under `Reject`, the next receive calls the producers' wake, and
  so does the drop of the consumer. The ring calls it once for all of its producers, so with
  several producers it must reach every producer that waits.
- After `SlotPool::try_fill` found no free slot, the release of the next slot calls the pool's wake.

A send to a consumer that has not found its queue empty since its last wake calls no wake, so a
consumer that keeps up costs its producers no wake call. The queue calls a wake on the thread that
sent, received or released, and the wake must return without blocking. A wake that comes before the
woken side starts to wait must stay pending until it does, as with `mio::Waker` and
`Thread::unpark`.

The `mio` feature implements `Wake` for `mio::Waker` (native targets only). The `async` feature adds
`TaskWake`, which wakes the task waker registered last: the task calls `register(cx.waker())`, then
tries the queue, and returns `Poll::Pending` when the queue is empty.

## Slot pool

```rust
use craft_queue::{Pool, Ring};

let mut pool = Pool::new(8)?.build(|| vec![0u8; 4096]);
let (first, first_rx) = Ring::new(4)?.single_producer();
let (second, second_rx) = Ring::new(4)?.single_producer();
if let Some(slot) = pool.try_fill(|bytes| read_into(bytes))? {
    first.try_send(slot.clone())?;
    second.try_send(slot)?;
}
```

`try_fill` takes a free slot and passes its value to the closure, which changes it in place: the slot
keeps the value it held when it was last released, so a buffer keeps its allocation. It returns
`Ok(None)` when no slot is free. An error from the closure, or a panic in it, puts the slot back. Each clone of a
`SlotRef` is one more handle, and the slot is free again once every handle is dropped. A handle that
outlives its pool keeps the value.

## Threads and costs

- `try_send`, `try_recv`, `send` and `try_fill` run on the calling thread and take no lock. They
  do not wait for an event, but they can spin and yield the thread while another thread is inside
  the same queue (see below). The wake a call makes runs on the calling thread too.
- Every queue stores its items in a `crossbeam-queue` `ArrayQueue`, allocated when the queue is
  built. A send or a receive that meets no other thread is one compare-and-swap on the queue's head
  or tail, the move of the item and an atomic store to its cell. A send under `DropOldest` that
  finds the ring full also takes the oldest item, which is one more compare-and-swap. A coalescing
  send stores the value in its key's one-item queue, taking the old value when there is one, and a
  send for a key without a waiting value also queues the key. Under contention a failed
  compare-and-swap is retried with `crossbeam-utils`' backoff, which spins and, after several
  failed tries, calls `std::thread::yield_now` (a system call) between tries.
- A send that queues an item adds a sequentially consistent fence and an atomic load of the
  consumer's state, and a load of the consumer's wake flag when the consumer has a wake. The fence
  is there on every ring, with or without wakes: it lets a send that races the consumer's drop empty
  the queue itself. A receive adds the same fence and flag load when the producers have a wake,
  which only a ring under `Reject` keeps. Either side adds an atomic swap when the other side
  waits. A send that replaces a coalesced value adds neither.
- A send that runs while the consumer is dropped can return `Ok`. The item is then dropped by the
  send or by the consumer's drop, so no item stays in a closed queue.
- A receive that reaches a cell that a send has claimed but not yet written spins until the write
  is done, with the same backoff, and a send that meets a receive in the same state does the same.
  The other side is then inside its own call, a few instructions from its end.
- A `SlotRef` clone is three atomic increments: the value's reference count, the slot's handle
  count and the pool's reference count. A drop is the three matching decrements. The drop of a
  slot's last handle also issues an acquire fence, returns the slot's index to the pool's free
  list and calls the pool's wake when the producer waits.
- A `Consumer` or `CoalesceConsumer` can move to another thread, but it is used from one thread at a
  time. A `Producer` has one owner, a `MultiProducer` or `CoalesceProducer` is cloned for each
  producer, and a `SlotPool` is filled by one producer.
- Capacities, key counts and slot counts run from 1 to `MAX_CAPACITY` (1,048,576). Each key of a
  coalescing queue holds its own one-item `ArrayQueue`: two cache-padded counters (256 bytes on
  x86_64 and aarch64) and one heap allocation for the value's cell, made when the queue is built. A
  queue of a million keys therefore takes several hundred megabytes and a million allocations.

## Benchmarks

```sh
cargo bench -p craft-queue
```

The benchmarks first run an allocation check: a counting global allocator counts the allocations of
10,000 rounds of each queue operation after one round of warm-up, and of 100,000 items streamed
between two threads, and the run fails when the count is above zero. `cargo test -p craft-queue`
runs the check and each benchmark once.

## License

Licensed under either of the MIT license or the Apache License, Version 2.0, at your option.
