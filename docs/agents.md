# Using Nodget from an agent

Nodget lets an agent find and prepare a tool on its own, and leaves the decision
to run a new tool with a person or their rules.

Two things run without that question, because they are your project's own
business. `nodget task` and a folder of your own run what is in the project.
`nodget add` changes the project's dependencies with its own manager. When nobody
is at a terminal it skips npm install scripts. Python packages without a wheel
can still run code while they are built, and so can a dependency fetched from
Git with npm before 11.9.

## Over MCP

```bash
claude mcp add nodget -- nodget mcp
codex mcp add nodget -- nodget mcp
```

The tools have the same names and answers as the commands. None of them can
approve a plan.

For several new tools at once, call `prepare` with the folder and `add`. The person
then gets one `nodget approve` command for all of them.

## From a shell

Add `--json`. Standard output then has one JSON document with a `schema` field
and Nodget never asks a question. When a tool runs, standard output is the
tool's own.

```bash
nodget search "convert heic to jpg" --json
nodget plan run npm:heic-cli@1.1.1 --json -- photo.heic
nodget apply p_0123456789abcdef --report report.json
```

| Exit code | Meaning | What to do |
| --- | --- | --- |
| 0 | Done, or the plan is already allowed | Go on |
| 2 | The command was written wrongly | Read the message |
| 10 | A person has to approve | Show them `nodget approve <plan>` and stop there |
| 11 | A rule refuses this tool | Choose another. Do not look for a way around it |
| 12 | No such name, or it could mean several things | Search by what the tool should do |
| 13 | This computer cannot run it | The message says what is missing |
| 14 | Something changed since the plan, or the plan is over a day old | Plan again |
| 15 | The source did not answer | Try later. Approved tools still run |
| 16 | A file does not match its hash | Do not retry. Tell the person |
| 17 | Another Nodget is changing the same tool | Try again in a moment |

A tool that ran keeps its own exit code, which can be one of these numbers.
`--report FILE` says who ended the run and why.

`--yes` is not an approval unless the person's own rules say so, and Nodget does
not take that change from a program. To let an agent use known tools freely, a
person runs `nodget rules allow`.

## What this does not stop

Nodget runs as you, and so does your agent. An agent that sets out to get round
Nodget can edit your rules file, point `NODGET_RULES` at another one, fake a
terminal, or call npm itself. The rules stop mistakes and bad suggestions, not
an agent working against you. For that, run the agent under another account or
in a container, where your rules file is read-only.

## A skill to copy

```markdown
---
name: nodget
description: Find and run developer tools safely. Use before npx, uvx, pipx, bunx, go run or cargo install, and when you need a tool you have not used in this project.
---

1. If you do not know the exact name, run `nodget search "<what it should do>" --json`. Never guess a package name.
2. Run `nodget plan run <tool> --json -- <arguments>`. Keep the `npm:` or `pypi:` part.
3. Exit code 0: run `nodget apply <plan>`. Exit code 10: tell the person what the tool is, who published it and why you need it, and ask them to run `nodget approve <plan>`. Then `nodget apply <plan>`.
4. Never add `--yes`, never edit the rules, and never fall back to npx or uvx when Nodget refuses.
5. For a package the project itself needs, use `nodget add <package>`. For the project's own tasks, use `nodget task`.
```

A skill that needs certain tools can carry them: `nodget prepare ./skill --add
pypi:ruff` writes `nodget.tools.json` beside `SKILL.md`, and `nodget prepare
./skill` gets the same files anywhere.
