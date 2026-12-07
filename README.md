# Amaru Light

A personal daemon that turns GitHub issues, or Jira issues, into pull
requests. It claims issues, works each one in a single agent CLI session
(Claude Code, Codex, IBM Bob or OpenCode), runs the project's checks, opens a pull
request and keeps fixing it from review feedback and CI until you merge it.
It never merges.

It is built for one person on a laptop, a home server or a cloud VM, not for
a team.

```text
claim → QUEUED → PREPARING → IMPLEMENTING → CHECKING → SELF_REVIEW → PUBLISHING
      → AWAITING_REVIEW ⇄ ADDRESSING_REVIEW → DONE (after you merge)
QUEUED → WAITING (for an issue it depends on) → QUEUED, by itself
any step → BLOCKED (with the reason on the issue) → resumes when unblocked
```

Amaru Light is in alpha: no stable release yet, and settings can still
change between versions.

## Documentation

The user documentation is on the
[Amaru website](https://amaru-oss.github.io/docs/amaru-light):

| Page | For |
| --- | --- |
| [Install](https://amaru-oss.github.io/docs/amaru-light/get-started/install) | Requirements, building from source, packages and the container image. |
| [Quickstart](https://amaru-oss.github.io/docs/amaru-light/get-started/quickstart) | From an empty directory to a first pull request. |
| [How it works](https://amaru-oss.github.io/docs/amaru-light/get-started/how-it-works) | Tickets, sessions, checks and reviews. |
| [Use](https://amaru-oss.github.io/docs/amaru-light/use) | Claiming issues, Jira tickets, steering tickets, handling reviews. |
| [Operate](https://amaru-oss.github.io/docs/amaru-light/operate) | Containers, GitHub access, the web interface, the prompt guard, troubleshooting. |
| [Reference](https://amaru-oss.github.io/docs/amaru-light/reference) | The CLI, the daemon and project files, environment variables, the result file. |

## Quick start

```sh
make install                     # web/dist, then target/release/amaru and amaru-guard
target/release/amaru serve       # state in ~/.local/share/amaru, page on 127.0.0.1:8765
```

Open the page: the setup checks the machine, stores the bot's GitHub token,
installs and signs in an agent CLI, and adds the first project. Everything it
sets can be changed later on the page, without a restart.

To manage the installation as code instead, write a daemon file
(`examples/daemon.yaml`, with `examples/project.yaml`) and start
`amaru -c amaru.yaml serve`; what the file declares is read only on the
page, and `kill -HUP` reads it again. `AMARU_CONFIG`, `AMARU_STATE_DIR` and
`AMARU_LISTEN` set the file, the state directory and the address.
`amaru doctor` prints the same checks as the setup.

Building from source needs Rust (see `rust-toolchain.toml`) and Node.js 22
or later, for the web page.

Container images are published to `ghcr.io/amaru-oss/amaru-light`:
`latest` for the newest release, `nightly` for `main` and `early-access`
for the rolling early-access build. See [releasing](docs/releasing.md).

## Safety

Worktrees separate changes, but they are not a sandbox. The agent and the
checks run with the daemon user's permissions and environment. Run the
daemon in a container or a VM, with a bot token that can only reach the
repositories it works on. The daemon pushes only to the branches it created
and never merges. The prompt guard, on by default, screens issue text and
review feedback with a local prompt injection classifier before the agent
reads them.

## Development

```sh
make check          # cargo fmt --check, clippy -D warnings, cargo test
make web-check      # the web page: type check, lint, format check, tests, build
make image-check    # build the base image and smoke-test it (podman or docker)
```

| Document | For |
| --- | --- |
| [Development](docs/development.md) | Building, testing, linting and CI. |
| [Architecture](docs/architecture.md) | Principles, components, modules and the ticket lifecycle in the code. |
| [Releasing](docs/releasing.md) | Nightly builds, versions and making a release. |
| [Engineering skills](.claude/skills/README.md) | Procedures for coding agents that work on this repository. |
| [The coding bot](docs/coding-bot.md) | Amaru Light's own bot, built from `coding-bot/`. |
| [A prompt to set up a coding bot](docs/coding-bot-prompt.md) | A prompt that has a coding agent make a project's bot image and settings. |

## License

Amaru Light is licensed under the [Apache License, Version 2.0](LICENSE).
