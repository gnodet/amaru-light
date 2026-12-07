# Install Amaru Light

This archive contains the `amaru` executable, the `amaru-guard` prompt
guard, example settings and an installer. Rust is not needed to run it. Use an archive that matches your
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

To manage the installation as code instead, declare runtimes and projects in
`config/amaru.yaml` (every key is in `config/examples/daemon.yaml` and
`config/examples/project.yaml`); the page then shows them read only, and
`kill -HUP` makes the daemon read the file again.

`./amaru doctor` checks Git, `gh auth status`, each agent CLI, the projects
and the prompt guard, as the setup does.
`./amaru status` lists the tickets.
