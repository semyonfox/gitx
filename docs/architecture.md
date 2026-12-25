# Architecture

Nodget is one Rust program. It is the command line tool, the MCP server and
the local page.

## From a name to a running tool

```text
npm:prettier
  spec      reads the name                          src/tool/spec.rs
  rules     may this source answer for it           src/tool/rules.rs
  adapter   exact version, every file, the facts    src/tool/{npm,pypi,cargo,golang,git,release}
  plan      all of it, under one number             src/tool/plan.rs
  decision  a rule, an earlier yes, or a person     src/tool/{decisions,ask,waiting}.rs
  folder    built once from checked files           src/tool/folder.rs
  start     the tool takes over                     src/tool/flow.rs
```

An adapter answers the same questions for its ecosystem: what exactly is this,
which files, who published it, how is it built and started. It uses the
ecosystem's own tools to resolve and to lay out files, and checks the result.

**A tool's number** is a hash of its contents: the source, the version, every
file's hash, the platform, the runtime's major version and whether install
scripts are included. Where a file was downloaded from is not part of it, so a
mirror gives the same number. An approval is for that number.

**A plan's number** covers the tool, the arguments, the name, the engine and
the sandbox. `apply` works out the number again and stops when it differs.

**Files** are kept once by hash in the cache (`src/tool/files.rs`). A tool
folder is built beside its final place, checked, made read-only and moved in,
so a power cut leaves either all of it or nothing. A lock per tool keeps two
Nodget processes out of each other's way, and a running tool holds one so that
cleaning up cannot remove it.

## Each source

| Source | Resolved with | Checked against | Laid out by |
| --- | --- | --- | --- |
| npm | `npm install --package-lock-only` | The registry's SHA-512, then every unpacked file | npm, Bun or pnpm, offline |
| PyPI | `uv` | PyPI's SHA-256 | `uv`, offline |
| crates.io | The registry index | The index's SHA-256 | `cargo install --locked --offline`, from the checked files |
| Go | The Go proxy | Go's public checksum log | `go build` with `-mod=readonly` |
| Git | `git ls-remote` | The commit | A checkout, filters and hooks off |
| GitHub release | The release's list of files | GitHub's hash. Older files have none, so the first copy is fixed | Unpacking, links outside refused |
| Nodget registry | npm's own protocol | The registry's Ed25519 signature | As npm |

npm tools can be laid out by three engines. They give the same files, and
`nodget doctor --time-engines` measures which is fastest here. npm resolves for
all of them, so the choice cannot change what runs.

When npm does not answer, a shared cache may stand in for it. Every file then
needs npm's own signature, checked against keys that ship with Nodget.

## Search

`src/find` keeps an SQLite index with three layers: a list that ships with
Nodget, a list from a registry or Homebrew that is refreshed in the background
once a day, and what live searches found. `question.rs` decides whether the
words are a name, an author or a need. `rank.rs` scores how well the words fit,
then prefers short, runnable and widely used tools. `known.rs` compares a name
with popular ones to notice invented and lookalike names. `tools/index` builds
the larger list, and `tools/bench/search` measures the ranking.

`src/catalog*.rs` and `src/search.rs` are the older search over this computer,
Git hosts and user catalogs. See [Catalogs](catalogs.md).

## What an agent sees

Every command can answer in JSON (`src/contract.rs`). A failure is a `Stop`
with a reason, an exit code and the next command to try. The MCP server
(`src/agent.rs`) starts the same program for each call, so both always behave
the same. Approving needs a terminal or the local page. The page
(`src/page`) listens on this computer only, on a random port, and needs the
one-time key from the link.

## Boundaries

- A tool runs with your account's access. `--sandbox` limits it on Linux with
  bubblewrap (`src/tool/sandbox.rs`): the system and tool folder read-only, the
  current folder writable, no other environment variables. If any limit cannot
  be applied, the tool does not start.
- An approved tool can still download and run other code while it works.
- Files are checked when a folder is built, not on every start. The folders are
  read-only, but another program with your account can change that.
- npm, Bun, pnpm, uv, Cargo, Go and Git are trusted to do their part.
- A `nodget.toml` in a repository names the entry point and what the tool says it
  needs. Those permissions are shown, not enforced. See the
  [example](../examples/nodget.toml).
