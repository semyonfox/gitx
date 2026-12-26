# Nodget

Nodget is a tool manager and registry, previously called GitX. It finds, checks and runs developer tools from npm, PyPI, crates.io, Go, Git and GitHub releases with one command.

It is built for coding agents first, and for the people who decide what may run. An agent can search, plan and run tools that are allowed. A person approves exact files once in a terminal or browser. After that, the same files start with no question and no network.

> Status: early, version 0.5.0. Commands may change before 1.0. Under the name Nodget, this build has only been run on Linux so far. Read [Limits](#limits) before you run code you do not trust.

## Shortest working example

An agent plans a run without executing anything. Nodget returns JSON and exits with `10` because nobody has approved these exact files yet.

```bash
nodget plan run npm:prettier --json -- --check README.md
```

Real output from Nodget 0.5.0, trimmed to the main fields, exit code `10`:

```json
{
  "action": "run",
  "answer": "needs_approval",
  "command": "prettier",
  "download_bytes": 3320483,
  "next": "nodget approve p_551ed79d01327b95",
  "packages": 1,
  "plan": "p_551ed79d01327b95",
  "publisher": {
    "from_ci": true,
    "name": "GitHub Actions",
    "proof": "reported"
  },
  "runs_install_scripts": false,
  "schema": "nodget.plan/1",
  "tool": "npm:prettier",
  "version": "3.10.3"
}
```

A person reviews the card and approves that plan once in their terminal:

```bash
nodget approve p_551ed79d01327b95
```

```text
Run npm:prettier 3.10.3
First time on this computer
What    Prettier is an opinionated code formatter
Who     jlongster and lydell, through GitHub Actions, first release 9 years ago
When    12 days ago, on 14 December 2026
Size    3.3 MB, 1 package
Reach   everything you can: your files, your programs and the network
With    --check README.md
Go ahead?  [y] yes, this version  [a] yes, and routine updates  [n] no  [?] more: y
Allowed: you approved it just now
Next: nodget apply p_551ed79d01327b95
```

The agent applies the plan. Future runs of those exact files start straight away, offline as well.

```bash
nodget apply p_551ed79d01327b95
```

```text
Checking formatting...
All matched files use Prettier code style!
```

For a full walkthrough, read [Getting started](docs/getting-started.md).

## Install

Once public, prebuilt archives for Linux, macOS and Windows on Intel and ARM will live on the [release page](https://github.com/semyonfox/nodget/releases). [Install, update and remove](docs/install.md) has the platform commands, checksum steps and GitX 0.4 migration instructions. Those release downloads were not run here because 0.5.0 is not published yet.

To build from a local checkout, you need Rust 1.89 or newer:

```bash
git clone https://github.com/semyonfox/nodget.git   # not run here: repository is not public under this name yet
cd nodget
cargo install --path . --locked
```

Check which sources and engines are usable on this computer:

```bash
nodget capabilities
nodget doctor
```

Tools still need their own runtime: Node.js and npm for npm tools, `uv` for PyPI, Cargo for crates, Go for Go modules, and Git for repositories. `nodget capabilities` reports every source and what is missing. `nodget doctor` checks `git`, `node`, `bun`, `deno`, `python3`, `python`, `npm`, `pnpm` and `yarn`.

## Everyday commands

| Task | Command |
| --- | --- |
| Find a tool by what it does | `nodget search "pdf to markdown" --limit 3` |
| Find a tool by author | `nodget search "by sharkdp" --limit 3` |
| Plan a run for an agent | `nodget plan run npm:prettier --json -- --check README.md` |
| Approve a waiting plan | `nodget approve <plan>` |
| Run an approved plan | `nodget apply <plan>` |
| Preview what would run | `nodget run npm:cowsay --preview` |
| Run once, nothing on `PATH` | `nodget run npm:cowsay -- hello` |
| Run inside a Linux sandbox | `nodget run --sandbox npm:cowsay -- hello` |
| Keep a tool as a command | `nodget install npm:prettier@3.0.0` |
| Check or apply updates | `nodget update prettier --check`, `nodget update prettier` |
| Go back to the previous version | `nodget undo prettier` |
| Add a dependency to this project | `nodget add zod` |
| List or run project tasks | `nodget task`, `nodget task dev` |
| Allow a scope without asking | `nodget rules allow "npm:@acme/*"` |
| Pin tools for a skill or folder | `nodget prepare ./skill --add pypi:ruff` |
| Manage tools and plans in a browser | `nodget page` |

Names carry their source: `npm:prettier@3.6.2`, `pypi:ruff@0.14.0`, `cargo:ripgrep`, `go:github.com/air-verse/air`, `github:owner/repo@v1.0.0`, `release:sharkdp/fd` and `brew:jq`. Without a version, Nodget picks the newest release that is at least 24 hours old to avoid freshly hijacked packages. Add `@latest` or a version to skip the wait.

Real output from `nodget search "pdf to markdown" --limit 3`:

```text
 1 npm:@opendocsg/pdf2md
   A PDF to Markdown Converter
   why: matches "pdf", "markdown"
 2 npm:md-to-pdf
   CLI tool for converting Markdown files to PDF.
   why: matches "pdf", "markdown"
 3 npm:@dudko.dev/pdf-to-md-cli
   Command-line PDF → Markdown converter
   why: matches "pdf", "markdown"

Next: nodget plan run npm:@opendocsg/pdf2md
Not checked: github (too slow to answer)
```

Every command and setting is in the [CLI guide](docs/cli-guide.md).

## How an agent uses Nodget

Use Nodget wherever an agent would otherwise run `npx`, `uvx`, `pipx`, `bunx`, `go run` or `cargo install`, and whenever it is unsure a package exists. Pass `--json` so stdout holds one JSON object with a `schema` field and Nodget never blocks on a prompt.

```bash
nodget search "convert heic to jpg" --limit 3 --json
nodget plan run npm:prettier --json -- --check README.md
nodget apply p_551ed79d01327b95 --report report.json
```

| Exit code | Meaning | What the agent does |
| --- | --- | --- |
| `0` | Done, or plan is already allowed | Continue |
| `10` | Needs a person's approval | Show the person `nodget approve <plan>` and stop |
| `11` | Refused by a rule | Pick another tool, do not work around it |
| `12` | Name not found, or source missing | Search by what the tool should do |

When a tool runs, stdout belongs to the tool and its own exit code is returned. Pass `--report report.json` so the agent can check `"ended_by": "tool"` versus `"ended_by": "nodget"`.

You can also connect Nodget over MCP. It exposes `search`, `plan`, `apply`, `prepare`, `installed`, `update`, `undo` and `remove` with the same answers, and no tool can approve a plan:

```bash
claude mcp add nodget -- nodget mcp   # not run here: external CLI registration
codex mcp add nodget -- nodget mcp    # not run here: external CLI registration
```

We tested `nodget mcp` directly over JSON-RPC with `initialize` and `tools/list`, and it returned all 8 tools.

For all exit codes, `nodget prepare` for multi-tool skills and a copy-paste agent skill, read [Using Nodget from an agent](docs/agents.md).

## How Nodget compares with npx and mise

Nodget does not try to beat `npx` or `mise` at their own jobs. Pick the tool that fits what you need.

| Area | Nodget | npx | mise |
| --- | --- | --- | --- |
| Ecosystems | npm, PyPI, crates.io, Go, Git, GitHub releases, system managers | npm | Many runtimes and tools via backends |
| Language versions | Leaves Node, Python and Go to `mise`, `uv` or your system | None | Core job |
| Startup speed | Slower on cold runs, 0.2.0 measured about 0.16 s extra on cold npm and pnpm | Direct via npm | Starts tools a little faster than Nodget |
| Discovery by need | Built-in search finds 41 of 50 everyday phrases, flags missing and lookalike names | Exact package name only | Registry name search |
| First-run approval | Fixes exact files, checks OSV, asks once, blocks `--yes` by default | Runs after prompt or `-y` | Installs and runs trusted config |
| Agent contract | `--json`, fixed exit codes, plan/approve/apply split, MCP server | No approval split | No approval split |
| Update safety | Diffs publisher, scripts and new packages, stopped on 4 of 55 popular tools, offline `undo` | Re-fetches on demand | Upgrades versions, no risk-diff prompt |

Use `mise` to manage language versions and when startup speed matters most. Use `npx` when you already know an npm package and trust it. Use Nodget when an agent or developer needs to find tools across ecosystems and keep a human approval step between a name and running code.

## Limits

- **Linux only so far under the new name.** Release archives are configured for Linux, macOS and Windows, but Nodget 0.5.0 has only been run on Linux under the name Nodget. macOS and Windows binaries are unsigned.
- **No code judgement.** Nodget shows publisher data, package lists, diffs and [OSV](https://osv.dev) reports. An approved tool can still be malicious.
- **No default sandbox.** Tools run with your account's access unless you pass `--sandbox` or `--no-network`. Sandboxing uses bubblewrap on Linux only, and the tool can still write to the current folder. If the host blocks user namespaces, Nodget exits `13` instead of running unsandboxed.
- **Same user boundary.** Because Nodget and a local agent both run as you, a hostile program running as you can edit `~/.config/nodget/rules.toml` or call `npm` directly. Run untrusted agents under a separate user or container with read-only rules.
- **Search gaps.** Search finds 41 of 50 everyday phrases. Offline search ships with about 4,000 well-known tools and misses many smaller packages.
- **No public Nodget registry yet.** `nodget:` packages and `nodget publish` need a self-hosted Nodget registry. The server is not in this repository.
- **No `--yes` bypass.** `--yes` does not approve anything unless a person turns on `yes_flag = true` in their own rules file. See [Build servers](docs/cli-guide.md#build-servers).
- **Project package managers stay in charge.** `nodget add` hands off to npm, pnpm, Yarn, Bun, uv, Poetry, PDM, Cargo or Go. Outside a terminal it skips npm install scripts, though Python source builds without wheels and npm versions older than 11.9 fetching Git dependencies can still run code while installing.

## Where to get help

Run `nodget --help` or `nodget <command> --help` for flags and examples.

| Document | Covers |
| --- | --- |
| [Getting started](docs/getting-started.md) | Step-by-step walkthrough with real 0.5.0 outputs |
| [Using Nodget from an agent](docs/agents.md) | JSON contract, every exit code, MCP and a skill to copy |
| [CLI guide](docs/cli-guide.md) | Every command, source prefix, rule and setting |
| [Install, update and remove](docs/install.md) | Downloads, checksums, GitX 0.4 migration and uninstall |
| [Architecture](docs/architecture.md) | How a name becomes checked files and where data lives |
| [Product scope](docs/product-scope.md) | What Nodget promises and what it leaves alone |
| [Catalogs](docs/catalogs.md) | On-device search, user catalogues and Git forges |
| [Contributing](docs/contributing.md) | Formatting, lints, tests, commit hooks and CI checks |
| [Decisions](docs/adr) | Architecture decision records |
