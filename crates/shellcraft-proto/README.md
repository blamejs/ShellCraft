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
