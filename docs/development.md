# Development

The commands and rules for changing Amaru Light's code. How the code is laid
out is in [architecture.md](architecture.md); how versions are published is
in [releasing.md](releasing.md). Coding agents working on this repository
start from the [engineering skills](../.claude/skills/README.md).

## Before you begin

- Rust at the release pinned in `rust-toolchain.toml`. Keep it on the same
  release as the Rust stage of the `Containerfile` and `RUST_TOOLCHAIN` in
  `coding-bot/Containerfile`.
- A C compiler, for the bundled SQLite.
- Node.js 22 or later, for the web page (`make web`).
- Podman or Docker, for the image checks.

## Build

```sh
make web            # the web page, built into web/dist
make install        # target/release/amaru and target/release/amaru-guard
make package        # dist/amaru-<version>-<target>.tar.gz for the host
make image          # localhost/amaru-light:latest
```

`make package TARGET=<triple>` builds another target, with its toolchain and
linker installed; Linux and macOS targets are supported. Check an archive
with `scripts/test-package.sh dist/amaru-<version>-<target>.tar.gz`. The
archive holds both binaries, the example settings, the installer and
launcher from `packaging/`, `packaging/INSTALL.md` and `README.md`.

### The prompt guard

`cargo build -p amaru-guard` downloads a prebuilt ONNX Runtime for the
target. Where the build cannot download it, build with
`--no-default-features --features load-dynamic` and point `ORT_DYLIB_PATH`
at a `libonnxruntime.so` 1.20 at run time.

## Check a change

```sh
make check          # cargo fmt --check, clippy -D warnings, cargo test
make web-check      # the web page: type check, lint, format check, tests, build
make image-check    # build the base image and run scripts/test-image.sh in it
```

`make check` and `make web-check` are what CI runs. Run `make image-check` when you change the
`Containerfile`, `packaging/container-entrypoint.sh` or anything the image
copies.

The crates follow the lint configuration of
[Wanaku](https://github.com/wanaku-ai/wanaku) (`clippy.toml` and
`[workspace.lints]` in `Cargo.toml`): no `unwrap`, `expect`, `panic` or
`unsafe` outside tests, short functions, and no `std::thread::spawn` or
`std::thread::sleep` (the daemon runs on tokio).

## Tests

- Unit tests live next to the code, for example `src/lifecycle/tests.rs`,
  `src/scheduler/tests.rs` and `src/web/tests.rs`.
- `tests/amaru_cli.rs` runs the command line end to end.
- `src/testing.rs` holds the shared test doubles: an in-memory forge, a
  scripted agent CLI and local Git remotes. The tests need no credentials
  and no network.
- `examples/amaru.yaml`, `examples/daemon.yaml` and `examples/project.yaml`
  are loaded by the tests; a new setting needs an entry there.
- `cargo test -p amaru-guard` runs a stand-in model through ONNX Runtime;
  `cargo test -p amaru-guard -- --ignored` downloads the real model and checks
  an issue and an attack.

When you run the tests from inside an agent session, unset
`CLAUDE_CONFIG_DIR` and `CODEX_HOME` first, so the tests cannot touch the
session's own agent settings.

## Run it locally

```sh
mkdir -p ~/amaru && cp examples/amaru.yaml ~/amaru/amaru.yaml
make serve CONFIG=~/amaru/amaru.yaml   # then open http://127.0.0.1:8765 for the setup
```

For a throwaway daemon, skip the file:
`AMARU_STATE_DIR=/tmp/amaru AMARU_LISTEN=127.0.0.1:8799 target/debug/amaru serve`.
Settings declared in a daemon file (`examples/daemon.yaml`) are read only on
the page.

## The web page

The page lives in `web/`: React, TypeScript, TanStack Router, Query, Table
and Form, Tailwind CSS and Radix UI, with the design tokens of the Amaru
website (`web/src/styles/foundations.css`). `make web` builds it into
`web/dist`, and the next `cargo build` embeds that folder
(`src/web/assets.rs`). `make install`, `make package` and the container
image build it first. A binary built without `web/dist` serves a short note
in its place; the API works either way.

To work on the page, start a daemon (`make serve CONFIG=...`) and run
`make web-dev`: the page reloads on every change and sends its API requests
to the daemon on `127.0.0.1:8765` (set `AMARU_URL` for another address). A
debug build of the daemon reads `web/dist` from disk, so `npm run build` is
enough to see a change there too.

The daemon sends a strict content security policy: scripts and styles only
from the page itself, plus a `<style>` element that carries a nonce, new on
every load, which the dialogs need. The API's shapes are in
`web/src/lib/api/types.ts` and, for workflows and runs,
`web/src/lib/api/workflow-types.ts`; keep them in step with the Rust
structs in `src/web/` and `src/workflow/`. The workflow canvas uses React
Flow; its stylesheet is imported from the bundle, never inline, and themed
with the semantic tokens in `web/src/features/workflows/canvas.css`.

## Prompts

The prompts in `prompts/` are compiled into the binary (`src/prompts.rs`).
Change the file and rebuild.

## Continuous integration

| Workflow | Runs on | Does |
| --- | --- | --- |
| `.github/workflows/ci.yml` | Pull requests, pushes to release branches (`X.Y.x`); called by `nightly.yml` | `make fmt-check`, `make clippy`, `make test`, and, when not called, an image build smoke-tested with `scripts/test-image.sh` on `amd64` and `arm64`. Publishes nothing. |
| `.github/workflows/nightly.yml` | Pushes to `main`, daily at 03:00 UTC, by hand | The checks, then the image build, smoke test and nightly tags. |
| `.github/workflows/early-access.yml` | By hand | The rolling early-access prerelease and image, through `publish.yml`. |
| `.github/workflows/release.yml` | `X.Y.Z` tags, or by hand | The release image, packages for Linux and macOS and the GitHub release, through `publish.yml`. |

The nightly image build and publishing live in the reusable
`.github/workflows/image.yml`; early access and releases share
`.github/workflows/publish.yml` and [JReleaser](https://jreleaser.org)
(`jreleaser.yml`). What each workflow publishes is in
[releasing.md](releasing.md).
