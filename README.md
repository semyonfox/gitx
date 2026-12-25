# Nodget

Find, check and run developer tools from npm, PyPI, crates.io, Go, Git and
GitHub releases with one command. It is made for coding agents, and for the
people who decide what may run. A person approves exact files once. After that
the same files start without a question or a network.

> **Status:** early. Expect commands to change before 1.0, and read
> [what Nodget does not do](#what-nodget-does-not-do) before you run code you do
> not trust.

```bash
nodget search "pdf to markdown"                # what is there, and why it fits
nodget run npm:prettier -- --check README.md   # asks once, runs, leaves nothing on PATH
nodget install pypi:ruff                       # keep it as a command
nodget update ruff && nodget undo ruff         # both show what changed
```

## Why

Running a tool once is a guess today. `npx name` fetches whatever has that
name and starts it. Coding agents do this all day, and the names they recall
are sometimes invented, renamed or retired.

Nodget puts three steps in between. Search works by what a tool does and says
when a name does not exist. A plan fixes the version, every file and every
dependency before anyone is asked. A yes covers those files only, so a new
owner, script or package asks again.

## Install

Files for Linux, macOS and Windows, on Intel and ARM, are on the
[release page](https://github.com/semyonfox/nodget/releases).
[How to install, update and remove Nodget](docs/install.md) has the commands. Or
build it with Rust 1.89 or newer:

```bash
git clone https://github.com/semyonfox/nodget.git
cd nodget
cargo install --path . --locked
nodget doctor
```

A tool needs the runtime it was written for: Node.js and npm for npm tools,
`uv` for PyPI, Cargo or cargo-binstall for crates, Go for Go modules, Git for
repositories. `nodget doctor` says which are there.

## For agents

Use Nodget wherever you would type `npx`, `uvx`, `pipx`, `bunx` or `go run`, and
whenever you are not sure a tool exists. Add `--json`: you get one JSON document
and never a question.

```bash
nodget search "convert heic to jpg" --json                 # by need. says when nothing fits
nodget plan run npm:prettier --json -- --check README.md   # exact version and files. runs nothing
nodget apply p_0123456789abcdef                            # does exactly that plan
```

| Exit code | Do this |
| --- | --- |
| 0 | Go on |
| 10 | A person has to approve. Show them `nodget approve <plan>` and stop there |
| 11 | A rule refuses this tool. Choose another |
| 12 | No such name. Search by what the tool should do |

Or connect it over MCP, with the same names and answers:

```bash
claude mcp add nodget -- nodget mcp
codex mcp add nodget -- nodget mcp
```

An agent can search, plan and run what is allowed. It cannot approve anything.
[Using Nodget from an agent](docs/agents.md) has every exit code and a short
skill to copy.

## For people

| You want to | Command |
| --- | --- |
| Find a tool | `nodget search "convert heic to jpg"` |
| Run it once | `nodget run npm:cowsay -- hello` |
| See what would run | `nodget run npm:cowsay --preview` |
| Keep it as a command | `nodget install npm:prettier` |
| Update, or go back | `nodget update prettier`, `nodget undo prettier` |
| Run it with less access, on Linux | `nodget run --sandbox npm:cowsay -- hello` |
| Add a package to your project | `nodget add zod` |
| Run a project task | `nodget task dev` |
| Say what may run without asking | `nodget rules allow "npm:@acme/*"` |
| Manage it all in a browser | `nodget page` |

Names carry their source: `npm:prettier@3.6.2`, `pypi:ruff`, `cargo:ripgrep`,
`go:github.com/air-verse/air`, `github:owner/repo@v1.0.0`,
`release:sharkdp/fd`, `brew:jq`. Every command is in the
[CLI guide](docs/cli-guide.md).

## What Nodget does not do

- **It does not judge code.** It shows who published something, when, what it
  contains, what changed and whether [OSV](https://osv.dev) lists a problem with
  it. A tool you approve can still be harmful.
- **It does not contain a running tool** unless you ask with `--sandbox`. That
  works on Linux only, and the tool can still change the folder you start it in.
- **It does not replace your project's package manager** or its lockfile.
- **It does not take `--yes` for an answer.** Approval comes from a person or a
  rule. A build server can [opt in](docs/cli-guide.md#build-servers).
- **It cannot stop a program that runs as you** from editing Nodget's own files.
  See [what an agent could still do](docs/agents.md#what-this-does-not-stop).

## Work on Nodget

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
| [Using Nodget from an agent](docs/agents.md) | JSON, exit codes, MCP and a skill |
| [Architecture](docs/architecture.md) | How a name becomes files that run, and where things are |
| [Product scope](docs/product-scope.md) | What Nodget promises and leaves alone |
| [Catalogs](docs/catalogs.md) | Searching this computer, your own lists and Git hosts |
| [Decisions](docs/adr) | Why some things are the way they are |
