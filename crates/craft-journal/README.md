# craft-journal

Write and read ordered session events in an append-only stream. A frame carries a sequence number,
two timestamps, an event kind, and up to 64 KiB of payload. Compression uses LZ4. The stream ID and
frame metadata are authenticated with the session key. Readers verify each frame before returning
its contents and distinguish a clean end from a truncated frame.

`Writer` accepts a caller-owned output stream. Its `append` result confirms that the writer accepted
the whole frame. With the `fs` feature, `Writer<File>::sync` separately requests durable storage.
It requests `F_FULLFSYNC` on macOS and uses `File::sync_all` on Linux and Windows.
Create new segments in a private directory, and finish syncing a segment before treating its contents
as durable. The caller provides the key, the nonce source, the first sequence, and the retention policy.
After creating a named segment on Linux, also sync the containing directory to make the name durable.
[Linux file and directory sync](https://man7.org/linux/man-pages/man2/fsync.2.html)

Use `try_append` with the segment's remaining byte budget to keep a frame whole at a segment boundary.
It returns the stored size on success. A frame that does not fit leaves the segment and sequence
unchanged. On the disk worker, `Writer<File>::rotate` syncs the previous segment and creates the next
file at a fresh path in the private segment directory before the caller retries the frame.

`scan_tail` reports the verified byte boundary and the next sequence. If a record ends before it can
be verified, replay the verified prefix and continue in a new segment. The original file stays intact
so the caller can retain it. A verification error on a fully read record is returned to the caller.

## On-disk format

Each record starts with a 64-byte header, followed by a 16-byte authentication tag and the sealed
compressed payload. Integers use little-endian byte order.

| Field | Bytes |
| --- | --- |
| Magic and version | 4 |
| Event kind | 1 |
| Reserved zero bytes | 3 |
| Sequence | 8 |
| Elapsed nanoseconds | 8 |
| Unix milliseconds | 8 |
| Decoded length | 4 |
| Compressed length | 4 |
| Nonce | 24 |

## Benchmark

Run `cargo bench -p craft-journal --bench frames` to measure append and verified replay for 4 KiB
and 64 KiB bursts. Add `-- --quick` for a shorter run. The benchmark reports raw payload throughput
and steady-state allocations. Append retains the timed output in a preallocated in-memory buffer.
The benchmark verifies that capture before measuring replay from it.
