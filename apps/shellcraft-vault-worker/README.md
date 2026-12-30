# shellcraft-vault-worker

`shellcraft-vault-worker` is the vault relay service, written in Rust on `workers-rs` and compiled to
`wasm32-unknown-unknown`. It stores and forwards each vault's signed, encrypted log and sees only
ids, public keys, sizes, hashes and times. The protocol and the per-vault state machine are
`craft-vault-relay`.

## Shape

- The front Worker checks the request's `Content-Length` (at most 1 MiB), its method, and its route
  with the protocol version and vault id. It answers a request that fails with 400, 404, 405, 413
  or 414, and sends one that passes to the vault's Durable Object.
- Each vault has one Durable Object, `VaultObject`, named by the vault id. It keeps the vault in
  its own SQLite storage: the log head, the entries, the enrolled devices with their keys and
  request counters, the devices' signed heads, and the items' key wraps. Every store call is one
  synchronous SQLite transaction, so two appends cannot fork the log.
- The object holds at most 64 requests at once and answers the next one with 429 and
  `Retry-After: 1`. It reads at most 1 MiB of body and answers a longer body with 413.
- The object verifies every request's signature against the vault's device list, the time against
  its own clock, and the device's counter against the one it stored, through `craft-vault-relay`.
  Appended entries are read in the vault log's entry format, version 1.
- Object uploads and downloads are answered with 501.
- No request creates a vault yet, so a deployment of this version serves no vault: a request with
  a valid route that is not refused with 413, 429 or 503 is answered with 401.

The object reads its database's schema without writing to it. A request to a vault that was never
created leaves the object's storage empty, and the schema is created in the transaction that
creates the vault. A database with an older schema is migrated on the object's first request. A
database that a newer version of the service migrated is left as it is, and the object answers
with 503 and writes the reason to its log.

## Settings

| Variable | Value |
|----------|-------|
| `VAULT_ENVIRONMENT` | `prod` or `staging`: the environment id requests must be signed for |
| `VAULT_HOST` | the host, with its port when it has one, that requests must be signed for |

The Durable Object namespace is bound as `VAULTS`. The object answers every request with 503 while
either variable is missing or invalid.

## Building

```sh
cargo install --locked worker-build@0.9.0
worker-build --release
cargo xtask worker-modules
```

`worker-build` writes the Wasm module and the JavaScript entry shim to `build/`, which is not
committed. `wrangler.toml` configures the local Workers runtime (`wrangler dev`) with the
`staging` environment and the host `localhost:8787`.

A release is read from `build/`: `build/worker/shim.mjs`, `build/index.js` and
`build/index_bg.wasm`. `cargo xtask worker-modules` fails when one of them is missing or was built
with the `runtime-testing` feature (see Tests). `wrangler.toml`'s build command ends with it, so
`wrangler dev` and `wrangler deploy` stop on such a build. Run it before you deploy modules from
`build/` in any other way.

## Release smoke

After building the release and installing the locked npm packages, run
`cargo xtask worker-runtime --release-smoke`. It uses the local `workerd` binary and checks
isolated copies of the three existing modules in `build/` before loading them on loopback.
The check confirms ordinary routing and that an unsigned request to an unknown vault leaves no
application tables. It needs locally cached Cargo dependencies for the example and performs
neither a package install nor a Worker rebuild.

## Tests

The tests run natively, with SQLite in memory in place of the Durable Object's storage:

```sh
cargo test -p shellcraft-vault-worker
cargo run --release -p shellcraft-vault-worker --example worker_bench
```

`cargo xtask licenses` requires an exact `workerd` version in `package.json` under
`devDependencies`. The version 3 `package-lock.json` must record that same version in the
top-level `workerd` package and all five supported platform packages (Linux x64 and ARM64,
macOS x64 and ARM64, and Windows x64). Every nonroot package record must declare a valid SPDX
expression that satisfies the Craft allowlist. An `OR` requires at least one allowed branch,
and an `AND` requires both. The `npm ci` step below handles transitive dependency
resolution and peer placement during installation.

`cargo xtask worker-runtime` runs the Worker in the local Workers runtime, `workerd`, and drives
its routes over HTTP. It needs Node.js 22.12 or later with `npm`, and `worker-build` 0.9.0 on
`PATH`. It runs these steps:

1. `npm ci --ignore-scripts` installs `workerd` at the version and hashes that
   `package-lock.json` pins.
2. `worker-build` builds the Worker with the `runtime-testing` feature, which adds two routes
   that a deployed Worker does not have: `POST /testing/<vault>/create` creates a vault with the
   body as its first entry, and `POST /testing/<vault>/rollback` runs a transaction that creates a
   table and then fails. The build goes to `shellcraft-vault-worker-runtime-<process id>` in the
   system's temporary folder, which is removed when the command ends. `build/` is not written.
   The command fails when `cargo xtask worker-modules` would accept this build.
3. The runtime's configuration is written to the same temporary folder, from `wrangler.toml`'s
   entry module, compatibility date, variables, Durable Object bindings and SQLite migrations.
4. The `worker_runtime` example starts `workerd`, creates a vault, appends and reads entries,
   publishes and reads heads, stores and reads key wraps, and checks the answers to a forged
   request, the object routes, a replayed request, requests to a vault that was never created, the
   failing transaction, bodies over 1 MiB, and more requests than the object holds at once. After
   `workerd` stops, it reads every Durable Object's SQLite file and fails when an object other
   than the created vault's holds a table.
