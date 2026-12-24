# GitX

Find, check and run developer tools from npm, PyPI, crates.io, Go, Git and
GitHub releases with one command. You approve exact files once. After that the
same files start without a question or a network.

> **Status:** early. Expect commands to change before 1.0, and read
> [what GitX does not do](#what-gitx-does-not-do) before you run code you do
> not trust.

```bash
gitx search "pdf to markdown"             # what is there, and why it fits
gitx run npm:prettier -- --check README.md   # asks once, runs, leaves nothing on PATH
gitx install pypi:ruff                    # keep it as a command
gitx update ruff && gitx undo ruff        # both show what changed
```

## Why

Running a tool once is a guess today. `npx name` fetches whatever has that
name and starts it. Coding agents do this all day, and the names they recall
are sometimes invented, renamed or retired.

GitX puts three steps in between. Search works by what a tool does and says
when a name does not exist. A plan fixes the version, every file and every
dependency before anyone is asked. A yes covers those files only, so a new
owner, script or package asks again.

## Install

Files for Linux, macOS and Windows, on Intel and ARM, are on the
[release page](https://github.com/semyonfox/gitx/releases).
[How to install, update and remove GitX](docs/install.md) has the commands. Or
build it with Rust 1.89 or newer:

```bash
git clone https://github.com/semyonfox/gitx.git
cd gitx
cargo install --path . --locked
gitx doctor
```

A tool needs the runtime it was written for: Node.js and npm for npm tools,
`uv` for PyPI, Cargo or cargo-binstall for crates, Go for Go modules, Git for
repositories. `gitx doctor` says which are there.

## Everyday commands

| You want to | Command |
| --- | --- |
| Find a tool | `gitx search "convert heic to jpg"` |
| Run it once | `gitx run npm:cowsay -- hello` |
| See what would run | `gitx run npm:cowsay --preview` |
| Keep it as a command | `gitx install npm:prettier` |
| Update, or go back | `gitx update prettier`, `gitx undo prettier` |
| Run it with less access, on Linux | `gitx run --sandbox npm:cowsay -- hello` |
| Add a package to your project | `gitx add zod` |
| Run a project task | `gitx task dev` |
| Say what may run without asking | `gitx rules allow "npm:@acme/*"` |
| Manage it all in a browser | `gitx page` |
| Share a package or a script | `gitx publish ./tidy.sh --public` |
| Run your own registry | [Hosting guide](deploy/registry/README.md) |

Names carry their source: `npm:prettier@3.6.2`, `pypi:ruff`, `cargo:ripgrep`,
`go:github.com/air-verse/air`, `github:owner/repo@v1.0.0`,
`release:sharkdp/fd`, `brew:jq`. Every command is in the
[CLI guide](docs/cli-guide.md).

## For agents and scripts

`--json` gives one JSON document and never asks a question.

```bash
gitx plan run npm:prettier --json -- --check README.md   # exit 10 means a person has to approve
gitx apply p_0123456789abcdef                            # does exactly that plan
```

Or connect it over MCP with `claude mcp add gitx -- gitx mcp` or
`codex mcp add gitx -- gitx mcp`. An agent can search, plan and run what is
allowed. It cannot approve anything. [Using GitX from an agent](docs/agents.md)
has the exit codes and a short skill to copy.

## What GitX does not do

- **It does not judge code.** It shows who published something, when, what it
  contains, what changed and whether [OSV](https://osv.dev) lists a problem with
  it. A tool you approve can still be harmful.
- **It does not contain a running tool** unless you ask with `--sandbox`. That
  works on Linux only, and the tool can still change the folder you start it in.
- **It does not replace your project's package manager** or its lockfile.
- **It does not take `--yes` for an answer.** Approval comes from a person or a
  rule. A build server can [opt in](docs/cli-guide.md#build-servers).
- **It cannot stop a program that runs as you** from editing GitX's own files.
  See [what an agent could still do](docs/agents.md#what-this-does-not-stop).

## Work on GitX

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test --all-targets --locked
git config core.hooksPath .githooks   # once per clone
```

CI runs these on Linux, macOS and Windows, with Rust 1.89 and a RustSec audit.
The commit hook refuses text files over 20,000 bytes, because they are hard to
read for people and agents. Older files that are still too big are listed in
`.githooks/token-baseline` and may only shrink: run
`.githooks/pre-commit --tighten` after shrinking one.

| Document | About |
| --- | --- |
| [Install, update, remove](docs/install.md) | On each kind of computer, and how to go back |
| [CLI guide](docs/cli-guide.md) | Every command and setting |
| [Using GitX from an agent](docs/agents.md) | JSON, exit codes, MCP and a skill |
| [Architecture](docs/architecture.md) | How a name becomes files that run, and where things are |
| [Product scope](docs/product-scope.md) | What GitX promises and leaves alone |
| [Host a registry](deploy/registry/README.md) | Set up, upgrade, back up and restore |
| [Catalogs](docs/catalogs.md) | Searching this computer, your own lists and Git hosts |
| [Decisions](docs/adr) | Why some things are the way they are |
