# Product scope

What GitX promises, who it is for and what it leaves alone. For how it works,
see [Architecture](architecture.md).

## What it is

One place to find, check, run and manage developer tools from any ecosystem,
with a registry of its own for public and private packages. It started as a
safer `npx` for Git repositories. That still works, and is now one source among
several.

It is built for coding agents that need a tool in the middle of a job, and for
the people who own the computer and the decision.

## What it promises

1. **A name is never enough to run code.** GitX first turns it into exact
   files: a version, every dependency and a hash for each.
2. **A yes covers those files.** Not the name, not the next version. A later
   version needs a new yes, or one that explicitly covers routine updates.
3. **Looking runs nothing.** Search, inspect, plan and preview never start a
   tool or its install scripts.
4. **The same answer for everyone.** A person, a script, an agent over MCP and
   the local page get the same facts. An agent cannot approve.
5. **What worked keeps working.** An approved tool starts offline. An update
   keeps the version before it. A failed install leaves the old one in place.
6. **Claims are shown as claims.** A publisher's name or a description comes
   from strangers, and GitX says how far each fact was checked.
7. **Search finds by need,** and says so when a name does not exist instead of
   offering the nearest spelling as if it were meant.

## The registry

- An npm file comes from the registry only when it has npm's hash and
  signature. Once anyone has used it, it stays available while npm is down.
- A name belongs to its owner for good. A published version never changes.
- A private name comes from one source. A public package with the same name is
  not even asked for.
- Anything published can be exported in npm's own format, and the whole
  registry can run on your own server.

## What it leaves alone

- **Your project's package manager.** GitX hands over to the one the lockfile
  names, and never converts a lockfile for speed.
- **Resolving and laying out packages.** npm, Bun, pnpm, uv, Cargo and Go do
  that. GitX fixes what they are given and checks what comes out.
- **Language versions.** mise, uv or your system installs Node and Python.
- **Administrator rights.** System packages are handed to their own manager,
  which asks for the password itself.
- **Judging code.** GitX can show an audit and who signed it. It does not call
  a tool safe.
- **Containing a tool,** unless you ask for the sandbox where one works.

It needs no account, no background service and no GitX server. Those are only
for publishing and private packages.

## When goals conflict

1. Exact files over a shorter command
2. An honest limit over a reassuring word
3. Asking a person over guessing
4. Working locally over needing a server
5. Doing few things predictably over copying every option of another tool
