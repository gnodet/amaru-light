# Remote host POC

Run agent turns and checks on other machines (MacBooks, for example)
while the daemon stays on a small server. The server keeps the database,
the forge access and the prompt guard; each host keeps a Git clone, runs
the agent CLI and sends the results back.

## What a host needs

- **Git** 2.38 or later.
- **The agent CLI** (Claude Code, Codex, IBM Bob or OpenCode) signed in
  under the user that runs `amaru host`. The host uses the CLI's own
  sign-in; named accounts in profiles are refused.
- **Read access** to every repository the daemon manages, through the
  host's own Git setup (SSH keys, credential helpers, `gh auth`). The
  host clones and fetches from GitHub; the server pushes.
- The same `amaru` binary as the server.

## Server setup

1. Set `hosts: {enabled: true}` in the daemon file and start `amaru
   serve`. The host protocol runs over the web server, so
   `web.enabled` must be on (the default). `hosts.enabled` is read at the
   start: a reload (`SIGHUP`) keeps it as it was.

   The daemon's machine keeps working on `max_parallel` tickets of its
   own beside the hosts. Set `max_parallel: 0` to leave every ticket to
   them: the daemon then only polls, talks to the forge and serves the
   page. It is refused with the hosts off, since nothing would run a
   ticket.

   The runtimes in the daemon file name paths and variables of the
   server's own machine. When a host keeps the CLI somewhere else — a
   Homebrew path on a Mac against a Linux server — or reaches a
   different endpoint, say so under its `--name`:

   ```yaml
   hosts:
     enabled: true
     hosts:
       macbook:
         agents:
           claude:
             command: /opt/homebrew/bin/claude
             env:
               ANTHROPIC_BASE_URL: http://10.0.0.2:8080
   ```

   `env` is merged over the runtime's, `command` and `args` replace it;
   everything else stays the runtime's. Without this the sign-in check on
   that host reports the CLI as not installed.

2. Generate a shared token and set it on the server:

   ```sh
   export AMARU_HOST_TOKEN=$(openssl rand -hex 32)
   ```

3. Put a reverse proxy in front of the daemon and expose only `/host/*`
   to the hosts. The proxy handles TLS; the daemon listens on
   `127.0.0.1`. A minimal Caddy example:

   ```
   amaru.example.com {
       handle /host/* {
           reverse_proxy 127.0.0.1:8765
       }
       respond 404
   }
   ```

## Running a host

```sh
AMARU_HOST_TOKEN=<token> amaru host \
    --url https://amaru.example.com \
    --name mac1 \
    --root ~/.amaru-host
```

`--root` is the only directory calls may touch (default `~/.amaru-host`).
An exclusive lock prevents two hosts from sharing a root. The host
creates it when missing, and keeps its instance ID in `.instance` so
that a restart reconnects without the 60-second name conflict wait.

On macOS, wrapping the command in `caffeinate -is` prevents sleep while
the host is busy.

Each host holds one ticket at a time. While it has one, no other ticket
is assigned to it. When the ticket ends, the host is free for the next
one. Checks run on the host without taking the slot.

### What a restart looks like

When the host process is killed (Ctrl-C, SIGTERM or `kill`), the agent
it was running is killed too. There is no "goodbye": the daemon sees the
host go offline when it has not polled for 60 seconds, and the ticket
waits for it (`WAITING_FOR_HOST`). In-flight calls fail with `HostGone`
after 10 minutes without a poll.

Starting `amaru host` with the same `--name` and `--root` reconnects at
once: the instance ID is read from `<root>/.instance`, so the daemon
recognises it as the same host rather than a name conflict. The ticket's
agent turn resumes the existing CLI session when it has one; only a
ticket with no session starts fresh with a context pack.

### Stopping a host

Ctrl-C, SIGTERM or SIGHUP stop the host gracefully: running processes
are killed and the host disconnects. Closing the terminal sends SIGHUP,
which does the same thing.

### Proxy

The host reads the proxy from the `HTTPS_PROXY` or `ALL_PROXY`
environment variable (not from macOS system settings). Set it before
starting the host:

```sh
export HTTPS_PROXY=http://proxy.local:8080
```

At startup the host logs which proxy it uses, or that none is set.

### Seeing which hosts are connected

`GET /api/hosts` returns a JSON array with each host's name, platform,
online status and the ticket it holds.

## How it works

The host makes only outbound HTTPS requests (long-polled). It never
listens. The protocol is JSON over HTTP:

- `/host/v1/hello` — register with a name and instance ID.
- `/host/v1/poll` — ask for work; held open for up to 25 seconds.
- `/host/v1/lines` — stream output of a running call.
- `/host/v1/done` — report that a call finished.

The server routes process and file operations through the hub
(`src/host/hub.rs`), which tracks connected hosts and their calls. A
`RemoteSite` (`src/host/remote.rs`) implements the `Site` trait so that
the lifecycle code runs on a host without knowing it.

A host that says hello takes no ticket until the server has checked that
its agents are signed in there: the wake its hello sends runs that check,
and each poll checks every online host again (one call per agent per
host). A job waiting for a host lets go of its ticket when the ticket's
own host goes offline or the ticket is cancelled, so the main loop can
still finish or cancel it.

Pushing works through Git bundles: the host creates a bundle of its
commits, the server fetches it into an incoming ref and pushes to
GitHub. The GitHub token never leaves the server.

## Known limits

- **Security boundary.** The agent runs as the macOS user and can reach
  that user's files, SSH keys, `gh` and Git credentials. Anyone with the
  host token or server control can run commands on the Mac.
- **`kill -9` leaves the agent running.** A host killed with `SIGKILL`
  cannot clean up its child processes. A restarted host then starts a
  second agent in the same worktree. Use Ctrl-C, `SIGTERM` or
  `SIGHUP` for a clean stop; they kill the agent before exiting.
- **Rerun cost.** A server restart, or a laptop offline for more than 10
  minutes, reruns the current turn and costs its tokens again.
- **Stuck tickets.** If a Mac never returns, the ticket must be cancelled
  and claimed again. Unpushed commits stay on that Mac.
- **Shared clone.** The server keeps one clone per repository. Two hosts
  publishing at the same time are serialized by a per-repo lock.
- **Git round trips.** Each Git command is a round trip through the hub,
  so the pre-turn remote check (about 20 commands) takes a few seconds.
- **Usage limits.** Both Macs share the usage limits of the subscription
  they use.
- **One ticket per host.** The host takes one ticket at a time.
- **No capability routing.** A new ticket goes to any free host that can
  take it, and to the daemon's own machine when none can and that machine
  has a slot (`max_parallel`). Moving tickets between hosts, multiple
  tickets per host, and capability-based host choice are left out.
- **Wanaku gateway on hosts requires a routable address.** When
  `wanaku.mcp_url` is a loopback address (`127.0.0.1`, `localhost`), a
  turn on a host skips the gateway and logs `MCP_SERVER_FAILED` with the
  reason. Set `wanaku.mcp_url` to an address the hosts can reach — for
  example, the same reverse proxy that serves the daemon's web page.
- **IBM Bob with MCP servers.** Bob reads its MCP servers from a settings
  file in `$HOME`, which the server cannot write on a host. A Bob turn
  that has MCP servers (the Wanaku gateway included) fails on a host
  rather than writing the server's `$HOME` or running without the
  gateway. Run such a Bob on the daemon's machine.
- **Disk page.** The Disk page lists the worktrees and free space of the
  daemon's machine and of each host, and measures a host's worktrees with
  `du` on the host. An offline host shows as unavailable. "Delete
  worktrees" acts on the daemon's machine only: the daemon deletes the
  left-over worktrees of the online hosts itself on each poll.
