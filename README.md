<div align="center">

<img src="design/images/amaru-light-logo.png" alt="Amaru Light" width="220">

# Amaru Light

**Turn GitHub and Jira issues into pull requests, with the agent CLI you already use.**

[![Release](https://img.shields.io/github/v/release/amaru-oss/amaru-light?sort=semver&color=0f766e)](https://github.com/amaru-oss/amaru-light/releases/latest)
[![Nightly](https://img.shields.io/github/actions/workflow/status/amaru-oss/amaru-light/nightly.yml?branch=main&label=nightly)](https://github.com/amaru-oss/amaru-light/actions/workflows/nightly.yml)
[![License](https://img.shields.io/github/license/amaru-oss/amaru-light?color=c9a227)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.98.1-orange?logo=rust)](rust-toolchain.toml)
[![Container](https://img.shields.io/badge/ghcr.io-amaru--light-2496ed?logo=podman&logoColor=white)](https://github.com/amaru-oss/amaru-light/pkgs/container/amaru-light)
[![Docs](https://img.shields.io/badge/docs-amaru--oss.github.io-0f766e)](https://amaru-oss.github.io/docs/amaru-light)

[Install](https://amaru-oss.github.io/docs/amaru-light/get-started/install) ·
[Quickstart](https://amaru-oss.github.io/docs/amaru-light/get-started/quickstart) ·
[How it works](https://amaru-oss.github.io/docs/amaru-light/get-started/how-it-works) ·
[Reference](https://amaru-oss.github.io/docs/amaru-light/reference)

</div>

---

A personal daemon that turns GitHub issues, or Jira issues, into pull
requests. It claims issues, works each one in a single agent CLI session
(Claude Code, Codex, IBM Bob, OpenCode, oh-my-pi or Kimi Code), runs the project's checks, opens a pull
request and keeps fixing it from review feedback and CI until you merge it.
It never merges.

It is built for one person on a laptop, a home server or a cloud VM, not for
a team.

Agents get tools through MCP servers: add one from the built-in catalog or
paste an install line from [mcpcatalog.dev](https://mcpcatalog.dev/), link it
to a role, and every profile of the role gets it on Claude Code, Codex,
OpenCode and oh-my-pi. Credentials stay in secrets, out of prompts and logs.
In the container, agents reach their HTTP MCP servers through a bundled
[Wanaku](https://github.com/wanaku-ai/wanaku) gateway, which records every
call in an audit log; `AMARU_WANAKU=0` turns it off. While it is on, every
agent gets every enabled HTTP server, whatever its role links: the links
narrow a turn's servers only with Wanaku off. Kimi Code gets no MCP servers
from Amaru yet.

```text
claim → QUEUED → PREPARING → IMPLEMENTING → CHECKING → SELF_REVIEW → PUBLISHING
      → AWAITING_REVIEW ⇄ ADDRESSING_REVIEW → DONE (after you merge)
QUEUED → WAITING (for an issue it depends on) → QUEUED, by itself
any step → BLOCKED (with the reason on the issue) → resumes when unblocked
```

This is a summary; every state is in
[the architecture](https://github.com/amaru-oss/amaru-docs/blob/main/08%20Engineering/amaru-light/architecture.md#ticket-lifecycle).

> [!NOTE]
> Amaru Light is in alpha: settings can still change between versions.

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
make install                     # web/dist, then target/release/amaru, amaru-guard and amaru-bot
target/release/amaru serve       # state in ~/.local/share/amaru, page on 127.0.0.1:8765
```

Open the page: the setup checks the machine, stores the bot's GitHub token,
installs and signs in an agent CLI, and adds the first project. Everything it
sets can be changed later on the page, without a restart.

To keep the settings as code or move them to another host, use
`amaru config export > config.yaml` and `amaru config apply config.yaml`
(`--dry-run` only lists the changes); `examples/daemon.yaml` and
`examples/project.yaml` show every key. An export holds no secrets. A daemon
file (`amaru -c amaru.yaml serve`, see `examples/amaru.yaml`) holds only what
the daemon needs to start. One of an earlier version may still declare
runtimes, projects and policy keys: they move into the database at the first
start, and the next release refuses them. An earlier version does not start on
a database that this one has opened: copy `amaru.db` before you upgrade.
A project that named a runtime now uses a profile of it. Its agents get the
role's text and the MCP servers set up in Amaru. On Claude Code these replace
the servers of the CLI's own configuration, which its agents had until now: add
the ones you need on the web page.
`AMARU_CONFIG`, `AMARU_STATE_DIR`
and `AMARU_LISTEN` set the file, the state directory and the address.
`AMARU_GITHUB_HOST` (or `github_host`) points the daemon at a GitHub
Enterprise host instead of github.com.
`amaru doctor` prints the same checks as the setup.

Several installations can share a repository: with `intake.shared_claims: true`
in the project, a ticket claims its issue with a ref
(`refs/amaru/claims/github-12`) in the repository before any agent turn, and
stops when another installation holds it. The bot needs the Write role there;
`amaru doctor` says when it is missing. A finished ticket deletes its claim,
except when its issue stays open (Jira, `tickets_from`, an analysis): then the
claim keeps the others off it. `amaru claims owner/name` lists the claims,
and `amaru claims release owner/name github-12` deletes one that an
installation which is gone left.

Building from source needs Rust (see `rust-toolchain.toml`) and Node.js 22
or later, for the web page.

Container images are published to `ghcr.io/amaru-oss/amaru-light`:
`latest` for the newest release, `nightly` for `main` and `early-access`
for the rolling early-access build. See [releasing](https://github.com/amaru-oss/amaru-docs/blob/main/08%20Engineering/amaru-light/releasing.md).

The image runs the early-access build of Wanaku, the MCP gateway, next to the
daemon (`--build-arg WANAKU_VERSION=0.3.1` builds it with a release). Its Admin
UI and management API listen on port 8080 with no authentication: publish
it only where you publish the web page (`-p 127.0.0.1:8080:8080`), and set
`AMARU_WANAKU_UI_PORT` when the host port is not 8080, so that the web
page's link finds it. Give `podman
stop` time for both to stop cleanly (`--stop-timeout 30`). Set
`AMARU_WANAKU=0` to run without it; agents then get their MCP servers
directly. Wanaku also holds ports 8081, 8083 and 8084 inside the container.

## Coding bots in containers

`amaru-bot`, built and packaged next to `amaru`, runs coding bots on a host
with Podman or Docker: each bot is a project image built on the base image,
started as the container `amaru-light-<bot>` with its own volume and a host
port it keeps. It publishes the bot's Wanaku Admin UI next to the web
page, on the bot's port plus `wanaku_port_offset` (100 by default). Its settings are in `~/.config/amaru-bot/config` (`amaru-bot
--help` lists them); the bot account's token goes to the container through the
runtime's environment, never its command line. `env.<NAME>.value` (or `.command`
to read it from a command, or `.source` from a file) sets another variable in
the container the same way, such as the key of a self-hosted model endpoint.

Install it on its own, without Rust, from a release (Linux or macOS, x86_64
or aarch64; `--prefix` picks another place than `~/.local/bin`):

```sh
curl -fsSL https://raw.githubusercontent.com/amaru-oss/amaru-light/main/install-amaru-bot.sh | sh -s -- --version early-access
```

Without `--version` it installs from the newest release; releases ship
`amaru-bot` from 0.2.0. Run it again to update.

```sh
amaru-bot new my-bot --type=rust --repo you/project --bot-login your-bot
podman build -t localhost/amaru-light-my-bot:dev my-bot
amaru-bot init                   # once: the config file and the bot's token
amaru-bot run my-bot             # prints the web address and its token
amaru-bot status | list | logs my-bot | stop my-bot
```

`amaru-bot new` writes a `Containerfile`, `amaru.yaml`, `amaru-config.yaml`, `project.yaml`,
`agent-instructions.md` and a README for a `bare` project (no toolchain, the
default), a `java` (Maven), a `rust` or a `go` one. The image builds on this
version's release of the base image, or on `early-access` for a development
build. Use your own bot account: a separate GitHub user with a token that
can only reach the repositories it works on.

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
make test-fast      # cargo test without the slow lifecycle:: and scheduler:: tests
make web-check      # the web page: type check, lint, unused code, format check, tests, build
make image-check    # build the base image and smoke-test it (podman or docker)
```

| Document | For |
| --- | --- |
| [Contributing](CONTRIBUTING.md) | How to propose a change, commits and pull requests. |
| [Development](https://github.com/amaru-oss/amaru-docs/blob/main/08%20Engineering/amaru-light/development.md) | Building, testing, linting and CI. |
| [Architecture](https://github.com/amaru-oss/amaru-docs/blob/main/08%20Engineering/amaru-light/architecture.md) | Principles, components, modules and the ticket lifecycle in the code. |
| [Releasing](https://github.com/amaru-oss/amaru-docs/blob/main/08%20Engineering/amaru-light/releasing.md) | Nightly builds, versions and making a release. |
| [Engineering skills](.claude/skills/README.md) | Procedures for coding agents that work on this repository. |
| [The coding bot](https://github.com/amaru-oss/amaru-docs/blob/main/08%20Engineering/amaru-light/coding-bot.md) | Amaru Light's own bot, built from `coding-bot/`. |
| [A prompt to set up a coding bot](https://github.com/amaru-oss/amaru-docs/blob/main/08%20Engineering/amaru-light/coding-bot-prompt.md) | A prompt that has a coding agent make a project's bot image and settings. |

## Contributors

<a href="https://github.com/amaru-oss/amaru-light/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=amaru-oss/amaru-light" alt="Contributors" />
</a>

Made with [contrib.rocks](https://contrib.rocks).

## Contributing

Issues and pull requests are welcome: read [CONTRIBUTING.md](CONTRIBUTING.md)
and the [Code of Conduct](CODE_OF_CONDUCT.md) first. Report security problems
privately, as [SECURITY.md](SECURITY.md) says.

## License

Amaru Light is licensed under the [Apache License, Version 2.0](LICENSE).
