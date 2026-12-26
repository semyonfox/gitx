# CLI guide

`nodget <command> --help` has examples for every command. This page explains how
they fit together.

## Names

A tool's name starts with where it comes from.

| Name | Is | Needs here |
| --- | --- | --- |
| `npm:prettier`, `npm:@biomejs/biome@2.0.0` | An npm package | Node.js and npm |
| `pypi:ruff@0.14.0` | A PyPI package | `uv`, which also gets Python |
| `cargo:ripgrep` | A crate, built here from its source | Cargo |
| `go:github.com/air-verse/air@v1.62.0` | A Go module | Go |
| `github:owner/repo@v1.0.0`, `gitlab:`, `codeberg:`, `gitea:host/owner/repo` | A repository with a `nodget.toml`. `#` and 40 characters name one commit | Git, and what the tool is written in |
| `release:owner/repo@v1.0.0` | The finished program on a GitHub release page | Nothing |
| `nodget:mira/shipit` | A package on a Nodget registry. There is no public one yet | `nodget login` for private ones |
| `brew:jq`, `apt:jq`, `dnf:jq`, `pacman:jq`, `winget:jqlang.jq` | A system package | That package manager |
| `./folder` | A folder of yours with a `nodget.toml` | What the tool is written in |

Without a version you get the newest one that is at least a day old. Hijacked
releases of popular packages are often removed within a day, so waiting avoids
many of them. It does not catch every bad release. Add `@latest` or a version
to skip the wait, or change it with `nodget rules set wait-hours 0`.

## Find a tool

```bash
nodget search "convert heic to jpg"   # by what it does
nodget search ripgrep                 # by name
nodget search "author:biomejs"        # by author (or "by sharkdp")
nodget search "pdf tools" --source pypi,npm --limit 5
nodget search "pdf tools" --offline   # only the lists saved here
```

Each result says why it is there. A name nobody has published is reported as
that, with real tools for the same job when there are any. A name one letter
away from a much more used one is marked. A retired tool comes with the
replacement its author named. Search never runs anything.

Nodget ships with a small list of tools and reads Homebrew's list once a day in
the background. `NODGET_INDEX` can name a larger list, in a file or at an
address. `tools/index/build.py` makes one.

`--device` searches only what is installed on this computer.
`--catalog` searches a list of your own. Both are in [Catalogs](catalogs.md).

## Run a tool once

```bash
nodget run npm:prettier -- --check README.md
nodget run npm:typescript --command tsc -- --version
nodget run pypi:ruff --preview
```

Everything after `--` goes to the tool. The first run shows who published it,
when, how big it is and anything unusual, and asks:

| Answer | Covers |
| --- | --- |
| `y` | These exact files |
| `a` | These files, and later versions with nothing risky in them, as described [below](#keep-a-tool) |
| `n` | Nothing. The plan is thrown away |
| `?` | Shows every package first |

After a yes, the same files start straight away, also with no network. Nodget
adds nothing to `PATH`, and `nodget cache prune` clears the files later.

npm install scripts do not run, and a tool that needs them says so. Add
`--allow-scripts` to include them in what you approve.

### Known problems

While planning, Nodget asks the open database at [osv.dev](https://osv.dev) about
the tool and everything it brings. Reported malware does not run. Other known
security problems are shown and leave the choice to you. Only names and versions
of public npm, PyPI, crates.io and Go packages are sent, never a private name.
`nodget rules set off osv` stops it.

Once a day, starting a tool you approved also checks in the background whether
it was withdrawn since. A withdrawn version keeps working and says so. One that
turned out to be malware no longer starts.

### With less access

`--sandbox` runs the tool with bubblewrap on Linux. It sees the system, the
folder you start it in and the network, but none of your other files or
environment variables. `--no-network` removes the network too. It can still
change the folder it was started in. When the system does not allow a sandbox,
the tool does not start.

## Plan, approve, apply

For when the one who asks is not the one who decides:

```bash
nodget plan run npm:prettier -- --check .   # fixes everything, runs nothing
nodget approve p_0123456789abcdef           # a person, at a terminal
nodget apply p_0123456789abcdef             # does exactly that
```

A plan lasts a day. If a rule changed or the plan was edited, `apply` stops.

## Keep a tool

```bash
nodget install npm:prettier          # a command called prettier
nodget install pypi:ruff --as ruff14
nodget install npm:prettier@3.0.0    # replaces the version you have
nodget list
nodget update prettier               # or --all, or --check to only look
nodget undo prettier                 # the version before, without a network
nodget remove prettier
nodget repair prettier               # when its files were damaged
```

Commands go in `~/.nodget/bin`. Nodget says so when that is not on your `PATH`. A
name that already runs something needs `--as`, and the question says what the new
command would start instead of.

`update` shows what changed and then does it. It stops to ask when there is a
new publisher, a new install script, a package that first appeared in the last
three months, when the command you use is gone, or when the release is older than yours,
retired or less than a day old. In a test with 55 popular
tools that happened 4 times. The previous version stays until the next update.

PyPI only has a name the author wrote, which anyone can write. When that changes
you see it, and the update goes on. A changed publisher the source did check
always stops.

Homebrew, apt, dnf, pacman and winget install for the whole computer. Nodget
shows what they would do and hands over. `sudo` asks for the password itself,
and `undo` does not cover these.

## Work in a project

```bash
nodget add zod                  # with the manager the project already uses
nodget add --dev npm:vitest
nodget task                     # lists tasks from package.json, deno.json, justfile and Makefile
nodget task test -- --watch
```

`nodget add` reads the lockfile to pick npm, pnpm, Yarn, Bun, uv, Poetry, PDM,
Cargo or Go. It never converts a lockfile, and stops when there are two of them or when a name
is one letter away from a better known one.

`nodget prepare --add npm:prettier` writes `nodget.tools.json`, which fixes exact
tools for a skill or a project. On another computer `nodget prepare` gets the
same files or fails. When several tools are new there, it lists them all with
one `nodget approve` command. `until` in that file is a date. Nothing published after it is
used, so the packages a tool depends on are also chosen the same way later.

## Rules

Rules say what may run without asking. They live in
`~/.config/nodget/rules.toml`.

```bash
nodget rules
nodget rules allow "npm:@acme/*" --reason "our own tools"
nodget rules ask npm:eslint
nodget rules refuse npm:left-pad
nodget rules forget npm:left-pad
nodget rules set wait-hours 72
```

| Setting | Meaning | Default |
| --- | --- | --- |
| `default` | `allow`, `ask` or `refuse` when no rule fits | `ask` |
| `wait-hours` | How old a release has to be | 24 |
| `yes-flag` | Whether `--yes` counts as an approval. Only your own file can switch it on | off |
| `cache-limit-mb` | Space for files no installed tool needs | 5000 |
| `engine` | `npm`, `bun` or `pnpm` for npm tools, or `auto` | `auto` |
| `shared-cache` | Address of a Nodget registry to get npm files from, or `off` | off |
| `off`, `on` | Switch a source such as `pypi`, or the `osv` check, off or on | all on |

A rule is for every version of a tool. `ask` wants a yes for each new version, and
one you approved stays approved. `refuse` and `off` also stop tools you approved
or installed.

Refuse beats ask, and ask beats allow. A project can add `.nodget/rules.toml`,
which can only make things stricter. A rule that loosens something needs a
person at a terminal.

### Build servers

Nobody is there to ask, so give the job a rules file of its own. Allowing only
the tools it needs is safest:

```toml
# ci/nodget-rules.toml, used with NODGET_RULES=ci/nodget-rules.toml
[[rule]]
tools = ["npm:prettier"]
answer = "allow"
```

Add `yes_flag = true` instead if every `--yes` in the job should count.

Rules cover what Nodget fetches. `nodget task` and a folder of your own run what the
project says, whatever the rules are.

`nodget approvals` lists every yes and every waiting plan. `nodget approvals
--forget npm:prettier` takes one back. An installed command goes on working until
you remove it.

## Private packages

```bash
nodget source add acme https://npm.acme.example --token-env ACME_TOKEN
nodget source bind "@acme/*" acme
```

From then on `@acme` packages come from that address only, also when a public
package has the same name. Binding a name needs a person at a terminal, because it
changes what the name means. For a build server, copy `rules.toml` there and point
`NODGET_RULES` at it. Nodget saves the name of the variable, never the
token.

For a Nodget registry, `nodget login https://registry.example` opens a page once.
Then `nodget run nodget:team/tool` works, and a source bound to the same address uses
that login. Public packages need no account. `nodget source use
https://registry.example` is enough.

## Share something

`nodget publish` needs a Nodget registry, and there is no public one yet. The
server is not part of this repository either, so for now this is for people who
already run one.

```bash
nodget publish --dry-run            # the files, and anything that looks like a secret
nodget publish --public             # this folder, to your Nodget registry
nodget publish ./tidy.sh --private  # a single script
nodget publish --to both            # and npm, with npm's own login
nodget unpublish nodget:mira/shipit@1.0.0 --reason "broken on macOS"
```

A release can be taken back for a short time. After that, or when others
depend on it, it gets a warning instead, so their installs keep working.

## In a browser

`nodget page` opens a page with waiting plans, tools, approvals, space and
settings. Only this computer can open it, only with the link Nodget prints, and
it stops when you close it. Everything on it has a command too.

## Space

```bash
nodget cache prune --dry-run
nodget cache prune
nodget cache clear
```

`prune` keeps what installed tools need. `clear` empties the cache. Installed
tools have their own copy and keep working.

| Place | Holds | Change it with |
| --- | --- | --- |
| `~/.nodget` | Installed tools, approvals, plans | `NODGET_HOME` |
| `~/.cache/nodget` | Downloads and search lists | `NODGET_CACHE_DIR` |
| `~/.config/nodget` | Rules and catalogs | `NODGET_RULES` |

Tool folders are read-only, so a tool cannot change itself. To delete one by
hand, run `chmod -R u+w` on it first.

## Older commands

`nodget inspect` shows a repository or package without running it. `nodget compare`
shows what changed between two versions. `nodget exec` runs an npm command
through npm or pnpm, as earlier versions did. It is for the few packages that
need several packages at once. `nodget run` is faster and remembers approvals.
