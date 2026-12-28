# Windows terminal session pipes

ShellCraft uses a local duplex pipe for each Windows terminal attachment. The host creates a
fresh endpoint and gives its name to the client through authenticated session discovery. The
server grants access to its owner and SYSTEM and rejects remote connections. The client uses
identification-level security QoS.

The desktop can also open the existing local daemon bootstrap pipe through the same IOCP worker.
The two endpoint types validate their own discovery names.

Create and drive the listener and connected pipe on their dedicated Windows IOCP worker. Accept
and connect run against a deadline. A timed-out accept consumes its listener so the next
attachment gets a fresh endpoint. A failed connect returns to the caller, which can request a
fresh attachment through the control channel.

The crate supplies the duplex byte stream. Session authentication, framing, bounded queues, and
UI notifications belong to its callers.
