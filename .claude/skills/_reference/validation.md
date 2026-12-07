# Validation

The gates a change must pass, and how to report them. Full detail is in
[docs/development.md](../../../docs/development.md).

## Gates

| Change touches | Run | Notes |
| --- | --- | --- |
| Rust (`src/`, `guard/`, `Cargo.*`) | `make check` | `cargo fmt --check`, `clippy -D warnings`, `cargo test`; what CI runs |
| The web page (`web/`) | `make web-check` | type check, oxlint, prettier check, Vitest, build |
| `Containerfile`, `packaging/`, anything the image copies | `make image-check` | podman or docker |
| Settings structs | `make check` | `examples/daemon.yaml` and `examples/project.yaml` are loaded by tests: add new keys there |
| `prompts/` | `make check` | prompts are compiled in; tests render them |

Narrow runs while you iterate: `cargo test --locked <module path>`,
`cargo test -p amaru-guard`, `cd web && npx vitest run src/lib/<file>.test.ts`.

## Environment traps

- **Agent sessions**: unset `CLAUDE_CONFIG_DIR` and `CODEX_HOME` before
  running the tests, so they cannot touch the session's own settings:
  `env -u CLAUDE_CONFIG_DIR -u CODEX_HOME make check`.
- **Toolchain**: CI uses the Rust pinned in `rust-toolchain.toml`. A newer
  local compiler can pass clippy where CI fails, notably
  `large_stack_frames` on big async functions. When `rustup` is not used
  locally, run clippy in the pinned image before pushing:

  ```sh
  podman run --rm -v "$PWD":/src:Z -v amaru-cargo:/usr/local/cargo/registry \
    -w /src -e CARGO_TARGET_DIR=/tmp/t docker.io/library/rust:1.98-bookworm \
    sh -c 'rustup component add clippy; cargo clippy --locked --workspace --all-targets -- -D warnings'
  ```

  Match the image tag to `rust-toolchain.toml`.
- **The web build is embedded**: a debug daemon reads `web/dist` from disk,
  a release build embeds it. Run `npm run build` (or `make web`) before
  checking a UI change in a running daemon.

## Seeing UI changes

Run a daemon (`make serve CONFIG=...`) and `make web-dev`, then check the
page in a browser (Playwright MCP when available). Check light and dark
themes, a narrow width, keyboard focus, and empty, loading and error
states. Compare with the Pencil frame (see [pencil.md](pencil.md)).

Screenshots never go into a commit. Keep them in a scratch directory and
attach them to the pull request body (`gh pr edit <n> --body-file body.md
--attach './shot.png#alt'`).

## Reporting

- Say which commands ran and their result. Quote the failing output.
- Never say tests pass without running them. If a gate was skipped, say
  which and why.
- List known limitations and follow-ups instead of hiding them.
