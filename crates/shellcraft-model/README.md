# ShellCraft runtime model

`SessionId` wraps the UUID the runtime assigns to a new terminal session. `SessionLifecycle`
tracks whether that session is starting, live, recovering its host, or ended. The identity survives
host recovery, and panes can detach without ending the session. An ended session keeps its first
outcome, so a delayed host event cannot bring it back to life.

The runtime decides whether the shell can survive host loss and supplies ordered observations from
the current host. This crate contains the state model. Future host, storage, and protocol code can
use it through their own integration points.
