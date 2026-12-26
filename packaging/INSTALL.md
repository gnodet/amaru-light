# Install Amaru Light

This archive contains the `amaru` executable, the `amaru-guard` prompt
guard, `amaru-bot` (runs coding bots in containers), example settings and
an installer. Rust is not needed to run it. Use an archive that matches your
operating system and CPU (see `TARGET`). Linux GNU builds also need a glibc
at least as new as the build machine's; for older systems build a musl
target.

Install Git, the GitHub CLI (`gh`) and your agent CLI (`claude`, `codex`,
`opencode` or IBM Bob's `bob`, with `BOB_API_KEY`) on the target machine and sign in to the
agent as the user who will run the daemon. SQLite is compiled into the
executable. The prompt guard is on by default; its first start downloads a
model of about 300 MB from Hugging Face.

The full documentation is at
<https://amaru-oss.github.io/docs/amaru-light>.

```sh
./install.sh
# Or choose a new, writable installation directory:
./install.sh "$HOME/bot/amaru"
```

No sudo is needed. The installer refuses to overwrite a nonempty directory.
The `amaru` launcher in the installation uses `config/amaru.yaml` unless you
pass `--config`.

`config/amaru.yaml` only says where the state lives (`config/data/`: the
database, a mirror clone of each repository and the ticket worktrees) and
where the web page listens. Start the daemon and open the page:

```sh
./amaru serve
```

The setup on the page checks the machine, stores the bot account's GitHub
token, installs and signs in an agent CLI and adds the first project. All of
it can be changed later on the page, without a restart.

To keep the settings as code, or to move them to another machine, use
`./amaru config export > config.yaml` and `./amaru config apply config.yaml`
(`--dry-run` only says what would change). Every key is in
`config/examples/daemon.yaml` and `config/examples/project.yaml`. A daemon
that runs takes the change on `kill -HUP`. An export holds no secrets and no
accounts.

`config/amaru.yaml` of an earlier version may still declare runtimes,
projects and policy keys. They are stored in the database at the first start,
in place of a copy set on the web page, which the earlier version ignored. The
daemon names them in a warning, and the next release refuses them: remove
them from the file.

A project that named a runtime now uses a profile of it. Its agents get the
role's text, and the MCP servers set up in Amaru instead of those in the
CLI's own configuration: add the ones you need on the web page. A runtime
whose name the page does not take (such as `Claude` or `claude.max`) is
reported: rename it on the page, or another host refuses an export of it.

An earlier version does not start on a database that this one has opened. To
have a way back, stop the daemon and copy `amaru.db`, with `amaru.db-wal` if
it is there, before the first start of this version.

`./amaru doctor` checks Git, `gh auth status`, each agent CLI, the projects
and the prompt guard, as the setup does.
`./amaru status` lists the tickets.
