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
make install        # target/release/amaru, amaru-guard and amaru-bot
make package        # dist/amaru-<version>-<target>.tar.gz for the host
make image          # localhost/amaru-light:latest
```

`make package TARGET=<triple>` builds another target, with its toolchain and
linker installed; Linux and macOS targets are supported. Check an archive
with `scripts/test-package.sh dist/amaru-<version>-<target>.tar.gz`. The
archive holds the three binaries, the example settings, the installer and
launcher from `packaging/`, `packaging/INSTALL.md` and `README.md`.

### The prompt guard

The guard's classifier is linked into the daemon as well as built as the
`amaru-guard` binary, so building either `amaru` or `amaru-guard` downloads
a prebuilt ONNX Runtime for the target (the default `download-binaries`
feature of both crates). Where the build cannot download it, build with
`--no-default-features --features load-dynamic` and point `ORT_DYLIB_PATH`
at a `libonnxruntime.so` 1.20 at run time:

```sh
cargo build -p amaru-light --no-default-features --features load-dynamic
cargo build -p amaru-guard --no-default-features --features load-dynamic
# Tests: both crates at once, with the features of each.
cargo test -p amaru-light -p amaru-guard --no-default-features \
  --features amaru-light/load-dynamic,amaru-guard/load-dynamic
```

Tests that need a model use the guard crate's stand-in
(`amaru_guard::stand_in`, feature `stand-in`): a tiny ONNX graph and
tokenizer that run in the real ONNX Runtime without the model download.

## Check a change

```sh
make check          # cargo fmt --check, clippy -D warnings, cargo test
make web-check      # the web page: type check, lint, format check, tests, build
make image-check    # build the base image and run scripts/test-image.sh in it
```

`make check` and `make web-check` are what CI runs. Run `make image-check`
when you change the `Containerfile`, `packaging/container-entrypoint.sh` or
anything the image copies.

The crates follow the lint configuration of
[Wanaku](https://github.com/wanaku-ai/wanaku) (`clippy.toml` and
`[workspace.lints]` in `Cargo.toml`): no `unwrap`, `expect`, `panic` or
`unsafe` outside tests, short functions, and no `std::thread::spawn` or
`std::thread::sleep` (the daemon runs on tokio).

## Tests

- Unit tests live next to the code, for example `src/lifecycle/tests.rs`,
  `src/scheduler/tests.rs` and `src/web/tests.rs`.
- `tests/amaru_cli.rs` runs the command line end to end.
- `tests/serve.rs` runs `amaru serve` end to end: the real daemon, `gh` and
  Git against `simhub/`, a small stateful stand-in for the GitHub API backed
  by bare Git repositories (with a Jira REST API under `/jira` for Jira
  projects), and `simhub-agent`, a scripted agent CLI that
  answers like Claude Code, Codex, IBM Bob or OpenCode (it tells which from
  its arguments) and follows a per-test `scenario.json` (see the comment at
  the top of `simhub/src/bin/simhub-agent.rs`). It logs every turn, and a
  prompt it cannot place fails the turn, so new prompt templates need a
  marker in its `KINDS` table. The daemon is set to `github_host:
  github.localhost`, so `gh` reaches simhub through `GH_HOST` (plain HTTP) and
  `HTTP_PROXY`; Git reaches its repositories through
  `url.<simhub remotes>.insteadOf=https://github.localhost/`.
  These tests need `gh`, Git 2.38 or later and the simhub-agent binary, so
  `cargo test` skips them; run them with `make itest`, which builds the agent
  first. A test plays the people around the bot through simhub's own
  methods: reviews, line and issue comments, a push to `main` by someone
  else, a merge, and `fail` to make chosen requests fail before or after
  GitHub would have acted on them. It can also kill the daemon and start it
  again. Each scenario ends with `check_invariants`: simhub had a route for
  every call (give it one when Amaru starts making a new call), no head has
  two open pull requests, and the bot never posts the same comment twice.
- `src/testing.rs` holds the shared test doubles: an in-memory forge, a
  scripted agent CLI and local Git remotes. The tests need no credentials
  and no network. The forge keeps GitHub's rules where they matter: its
  `issue()` refuses pull request numbers, `merge().await` lands the latest
  pull request on upstream `main` with a merge commit and closes the issues
  its body closes, and `close()` and `set_mergeable()` act on one pull
  request.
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

### Screenshots

`make screenshots` takes screenshots of the page of the checked-out commit
into `web/screenshots/`: each screen listed in
`web/e2e/screenshots.spec.ts`, in light, dark and narrow layouts. Commit
first: uncommitted changes are not in them. `PR=<number>` takes a pull
request's head instead, without checking it out, and `REF=<revision>`
another commit. It needs only podman or docker: Playwright runs in its
official image, whose version must match the exact `@playwright/test`
version in `web/package.json`. The page gets the made-up answers of
`web/e2e/fixtures.ts`, not a daemon, so the screenshots never show real
data, and a request without an answer fails the run.
`SCREENS=ticket,projects` limits the run to some screens.

The page's code is treated as untrusted: its committed `web/` folder is
piped into a container volume, its dependencies install without their
install scripts and without its `.npmrc`, and the run stops if
`package.json` or `package-lock.json` names a package from anywhere but the
npm registry; the page is built and captured without network access and
without any host folder; a last container copies out only the PNG files.
The Makefile and `scripts/screenshots.sh` themselves run on the host, so
when you run it on a pull request's branch, check that the pull request
does not change them.

After reviewing the pull request, check out its branch and run
`make screenshots`, then
`make attach-screenshots PR=<number>` to post them as a comment
(`gh pr comment --attach`, which needs push access). It refuses
screenshots of any commit but the pull request's head, or of a run that
failed, and attaches only regular PNG files.

## Prompts

The prompts in `prompts/` are compiled into the binary (`src/prompts.rs`).
Change the file and rebuild.

## Continuous integration

| Workflow | Runs on | Does |
| --- | --- | --- |
| `.github/workflows/ci.yml` | Pull requests, pushes to release branches (`X.Y.x`); called by `nightly.yml` | `make fmt-check`, `make clippy`, `make test`, the web page's type check, lint, format check, tests and build (`make web-check`), and, when not called, an image build smoke-tested with `scripts/test-image.sh` on `amd64` and `arm64`. Publishes nothing. |
| `.github/workflows/nightly.yml` | Pushes to `main`, daily at 03:00 UTC, by hand | The checks, then the image build, smoke test and nightly tags. |
| `.github/workflows/early-access.yml` | By hand | The rolling early-access prerelease and image, through `publish.yml`. |
| `.github/workflows/release.yml` | `X.Y.Z` tags, or by hand | The release image, packages for Linux and macOS and the GitHub release, through `publish.yml`. |

The nightly image build and publishing live in the reusable
`.github/workflows/image.yml`; early access and releases share
`.github/workflows/publish.yml` and [JReleaser](https://jreleaser.org)
(`jreleaser.yml`). What each workflow publishes is in
[releasing.md](releasing.md).
