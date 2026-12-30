# ShellCraft

ShellCraft is a native terminal project for macOS, Windows, and Linux, written in Rust.
The desktop preview includes a split terminal workspace, an agent session, accounts, hosts and
lanes, a command palette, and settings with the vault and project profile. The preview uses sample
data and disables actions that need a backend.
`ROADMAP.md` lists the planned milestones.

![ShellCraft desktop preview with a project sidebar and two terminal panes](docs/images/main-window.png)

[Tools menu](docs/images/tools.png) · [Accounts](docs/images/accounts.png) ·
[Hosts and lanes](docs/images/hosts-and-lanes.png) · [Agent session](docs/images/agent-session.png) ·
[Command palette](docs/images/command-palette.png) · [Settings](docs/images/settings.png)

The [ShellCraft repository](https://github.com/blamejs/ShellCraft) hosts the source code.

## Build

ShellCraft needs Rust 1.95 or newer.

Run the desktop preview with `cargo run -p shellcraft` from a graphical session. For available
screens and the PNG capture command, see the [preview screenshot guide](docs/README.md#preview-screenshots).

```sh
cargo xtask ci
```

`ci` runs these steps in order and stops at the first failure:

| Step | What it checks |
|------|----------------|
| `fmt` | `cargo fmt --all -- --check` |
| `egui-fork` | checks the pinned egui fork, craft-libs, and `winit` revisions in resolved packages and unused patches, and checks that resolved packages include at most one version of `windows` |
| `clippy` | every workspace target with warnings as errors and the [features enabled by CI](xtask/src/main.rs), including journal filesystem support and palette import |
| `test` | workspace tests with the same CI features, followed by the `xtask` package tests |
| `test-lint` | tests that a wrong result can pass, in the lines changed since a base; `AGENTS.md` › Tests describes the rules and the base |
| `layers` | each crate depends only on crates in its own layer or a lower one, and the crate manifests follow the rules in `AGENTS.md` |
| `unsafe` | `unsafe` code appears only in the modules that `AGENTS.md` lists, and the crate lints forbid it everywhere else |
| `assets` | every image, font, sound or other binary file has a row in `ASSETS.md` |
| `brands` | user-visible text names no other terminal app |
| `secrets` | no file Git tracks or would add holds a key or token with a known prefix, a JSON Web Token, a private-key header, a random-looking password in a URL or a high-entropy value assigned to a name such as `api_key` |
| `licenses` | every dependency's license is on the Craft license allowlist, or is MPL-2.0 for a crate that `deny.toml` names; every dependency comes from crates.io or a storytold Git repository at a pinned `rev`; no dependency is yanked or has a RustSec advisory, except the advisories that `deny.toml` ignores with a reason (`deny.toml`, through `cargo deny`) |
| `formats` | the rows of the format registry, the fixtures of each format version and the format tags in the sources; `AGENTS.md` › Save formats lists the formats it does not find |
| `hotpath` | explicit lock identifiers in the declared hot-path Rust sources, with advisory allocation warnings |
| `docs` | the generated command and MCP reference match the command registry |
| `wasm` | the crates that build for the web compile for `wasm32-unknown-unknown` |

Each step also runs on its own, for example `cargo xtask clippy`. The `licenses` step needs
the network and the cargo-deny version listed in the [CI workflow](.github/workflows/ci.yml).
The `wasm` step needs the target:
`rustup target add wasm32-unknown-unknown`. The crates it checks are listed in `xtask/src/wasm.rs`.
This WebAssembly check compiles the journal format with filesystem support disabled.
`cargo xtask ci --report <file>` also writes the result
of each step to `<file>` as JSON.

Run `cargo run -p shellcraft-cli -- app version` to print the local ShellCraft version as JSON. To query a
running daemon or use an isolated runtime directory, see the [local daemon guide](docs/daemon.md).
Run `cargo run -p shellcraft-cli -- app docs` to regenerate the command reference.

To read property-list color schemes in workspace code, see the
[terminal palette import API](docs/README.md#importing-terminal-palettes-in-rust).

`cargo xtask version` prints the workspace version, and `cargo xtask version set <version>` changes
it in `Cargo.toml` and `Cargo.lock`.

`cargo xtask bench` runs the end-to-end suite. It measures terminal parsing and grid updates,
session lifecycle events, and decoding and sequencing screen updates.
`cargo xtask bench --platform` measures native PTYs, ordinary process completion, and output capture
throughput on macOS, Windows, and Linux. It also measures native session input-to-screen round
trips on all three platforms. Windows reports process launch time separately from completion time.

Add `--quick` to use shorter workloads. Each suite writes the benchmark output and a
`report.json` with the host and commit to `bench/` in Cargo's target folder, or to the folder
`--out <dir>` names. See [Benchmarks](AGENTS.md#benchmarks) for the benchmark rules.

`cargo xtask` builds with `--locked`, so it stops when `Cargo.lock` does not match `Cargo.toml`.
If `version set` stops before it updates `Cargo.lock` and no other `version set` is running, run
`cargo update --workspace`, then run `version set` again.

`cargo xtask release-ready` counts the pull requests merged into `main` since the previous alpha
tag (`v<version>-alpha.<n>`), or since the root commit while there is no alpha tag, and lists them
with their authors as mentions. After the first alpha tag, the command exits 0 at 50 or more and 1
below 50. Before the first alpha tag, it exits 1 at any count. The first alpha also needs release
signing identities, update signing keys, and the self-updater. An error returns 2.

The command reads pull requests with `gh`. Sign in to `gh` or set `GH_TOKEN` before running it.
Each run makes one request for every 100 closed pull requests. `--ref <revision>`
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
