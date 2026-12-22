# ShellCraft

ShellCraft is a native terminal for macOS, Windows and Linux, written in Rust. It is in early
development: the repository holds the Cargo workspace and its checks, and the terminal itself is not
built yet. `ROADMAP.md` lists the planned milestones.

Repository: https://github.com/blamejs/ShellCraft

## Build

ShellCraft needs Rust 1.95 or newer.

```sh
cargo xtask ci
```

`ci` runs these steps in order and stops at the first failure:

| Step | What it checks |
|------|----------------|
| `fmt` | `cargo fmt --all -- --check` |
| `egui-fork` | checks the pinned egui fork, craft-libs, and `winit` revisions in resolved packages and unused patches, and checks that resolved packages include at most one version of `windows` |
| `clippy` | `cargo clippy --workspace --all-targets -- -D warnings` |
| `test` | the workspace tests, then the tests of the `xtask` package |
| `layers` | each crate depends only on crates in its own layer or a lower one, and the crate manifests follow the rules in `AGENTS.md` |
| `licenses` | every dependency's license is on the Craft license allowlist, or is MPL-2.0 for a crate that `deny.toml` names; every dependency comes from crates.io or a storytold Git repository at a pinned `rev`; no dependency has a RustSec advisory or is yanked (`deny.toml`, through `cargo deny`) |
| `formats` | the rows of the format registry, the fixtures of each format version and the format tags in the sources; `AGENTS.md` › Save formats lists the formats it does not find |
| `wasm` | the crates that build for the web compile for `wasm32-unknown-unknown` |

Each step also runs on its own, for example `cargo xtask clippy`. The `licenses` step needs
the network and cargo-deny: `cargo install cargo-deny --locked`. The `wasm` step needs the target:
`rustup target add wasm32-unknown-unknown`. The crates it checks are listed in `xtask/src/wasm.rs`.
`cargo xtask ci --report <file>` also writes the result
of each step to `<file>` as JSON.

`cargo xtask version` prints the workspace version, and `cargo xtask version set <version>` changes
it in `Cargo.toml` and `Cargo.lock`.

`cargo xtask bench` runs the end-to-end benchmarks and `cargo xtask bench --platform` the
benchmarks for the operating system it runs on; `--quick` makes a short run. The output of each
benchmark and a `report.json` with the host and the commit go to `bench/` in Cargo's target folder,
or to the folder `--out <dir>` names. Neither set has a benchmark yet, so both write a report with
no benchmarks. `AGENTS.md` describes the benchmarks.

`cargo xtask` builds with `--locked`, so it stops when `Cargo.lock` does not match `Cargo.toml`.
If `version set` stops before it updates `Cargo.lock` and no other `version set` is running, run
`cargo update --workspace`, then run `version set` again.

`cargo xtask release-ready` counts the pull requests merged into `main` since the previous alpha
tag (`v<version>-alpha.<n>`), or since the root commit while there is no alpha tag, and lists them
with their authors as mentions. An alpha release needs 50. The command exits 0 at 50 or more, 1
below that and 2 on an error. Before the first alpha tag it exits 1 at any count and lists what the
first alpha also needs. It reads the pull requests with `gh`, so `gh` must be signed in or
`GH_TOKEN` set; each run makes one request for every 100 closed pull requests. `--ref <revision>`
counts up to a revision other than `origin/main`, and `--tag <tag>` names the alpha tag being
released, which is not taken as the previous one. The command stops with an error when the clone
is shallow, when its alpha tags differ from the ones on GitHub, or, without `--ref`, when
`origin/main` differs from `main` on GitHub (`git fetch origin` brings it in line). The error lists
each alpha tag that differs. When `origin` is the repository `gh` checks,
`git fetch origin --tags --force --no-prune` updates the tags that are on GitHub and keeps the tags
that are only in this clone. If such a tag is the alpha being released,
pass it with `--tag`. Delete any other tag the error marks as only in this clone with
`git tag -d <tag>` once nothing needs it.

## License

The code is licensed under either of the MIT license ([LICENSE-MIT](LICENSE-MIT)) or the Apache
License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE)), at your option.

The app icon in `assets/app-icon/` is not covered by that license. It is all rights reserved by
blamejs; see [assets/app-icon/LICENSE.txt](assets/app-icon/LICENSE.txt) for the terms under which
it may be used.
