# ShellCraft session protocol

The screen receiver tracks the last successfully applied frame in one session. A full screen
frame can replace any older screen. A damage delta names the screen it changes. It can skip
sequence numbers when the producer coalesces changes against that same base.

Inspect frames before applying them. Ignore stale frames and request a full screen when a delta
names a different base. Commit only after the frame is applied. A failed application or a request
for a full screen leaves the last applied sequence available for later frames. The caller creates
a new tracker when the sender restarts its sequence.

The state is one optional sequence number. The receiving thread owns it. Inspection and commit
take constant time and do not allocate, wait, or perform I/O. The tracker supplies no byte format,
transport, or grid renderer.

`cargo bench -p shellcraft-proto --bench damage_sequence -- --quick` measures delta commits and
checks allocation counts.

## Native session framing

Each frame starts with a 16-byte little-endian header containing a 32-bit payload length, a
16-bit wire version, a 16-bit message kind, and a 64-bit sequence. Version 1 allows up to 64 KiB
of payload per frame. The receiver rejects unsupported versions, unknown operations and
oversized payloads as soon as the header arrives. An incomplete frame consumes no bytes.

`wire::Frame` borrows from the caller's receive buffer and returns the unread suffix. Decoding
takes constant time per frame and performs no allocation or I/O; the transport authenticates its
peer, owns the buffers, and controls whether each operation is allowed in the current session.

With `local-session` enabled, `wire::terminal` also provides fixed-size payloads for attachment,
lifecycle status and input acknowledgments. The client attaches using the 16-byte session UUID.
The server sends a status before streaming the first viewport. An input acknowledgment echoes
the client's sequence so it can distinguish a queued input event from a known rejection.
Both sides use `supports_native_size` to accept nonempty viewports of up to 512 columns by 256 rows.

A viewport update uses one or more consecutive keyframe or delta parts with the same screen
sequence, followed by an empty `ScreenCommit` frame for that sequence. Each part stays within
the frame limit. `wire::screen` checks each part's metadata and cell values. A row starts
with its wrap flag and has one four-byte cell value for each column. `ScreenAssembly` checks
consistent geometry, cursor and base sequence, contiguous part indices and disjoint row ranges.
It requires a keyframe to cover every visible row and accepts a commit only after all parts
arrive. The client applies staged rows after commit and requests a keyframe when the assembly
fails or a delta does not match its current screen sequence.
