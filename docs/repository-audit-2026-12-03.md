# Repository audit, 2026-12-03

Base: `7366b7d` (main at `7cfd5cd` plus the uncommitted shim repair and release
workflow work). Branch: `audit/2026-12-03`.

Blind reviewers: Fable 5.2, Grok 4.7, DeepSeek V4.1 Flash Free, Seaglass Alpha
Free. Security review: Opus 5.5. Every finding below was checked against the
code before it went into the plan. Reviewer initials: F Fable, G Grok, D
DeepSeek, S Seaglass, O Opus security.

## Decision

GitX does not hold its own security promise yet. Four separate paths let code
run that the preflight never showed or never asked about. Those come first.
After that, the robustness bugs, then speed, then structure.

## Taken

### Security and correctness, high

| ID | Problem | Where | Found by | Fix |
| --- | --- | --- | --- | --- |
| S1 | `ls-remote` tail matching lets `refs/heads/x/main`, `refs/tags/x/main` or `refs/heads/x/HEAD` win over the real ref | `git.rs` `resolve_ref` | F G O (all proved) | Keep only exact refnames: `HEAD` when asked for `HEAD`, otherwise `refs/tags/N^{}`, `refs/tags/N`, `refs/heads/N`, or the exact name when it starts with `refs/`. Error when a tag and a branch both match |
| S2 | Tag resolution uses the abbreviated packument, which has no `scripts`, so the lifecycle and deny scan sees nothing. The script-less version is then cached as the exact version | `npm.rs` `fetch_metadata`, `write_version_cache` | F O S | After resolving a tag, fetch the full version document and scan and cache that. Read `hasInstallScript` and treat `true` with no `scripts` as a lifecycle finding. Never cache abbreviated data as an exact version |
| S3 | `install` and `update` never build a preflight or ask, and shims bake in `--yes` | `install.rs` | F O | Build the same preflight as `run` and `exec`, show it, and call `confirm_if_needed`. Add `--yes` to `install` and `update`. The shim's `--yes` then skips the prompt for a pin that was shown and accepted. The bytes behind that pin are not re-checked on each run, see Deferred |
| S4 | npm exec honours the project `.npmrc` (registry, allow-scripts) and a checked-in `node_modules/.bin`, so it can run something other than what was inspected | `npm.rs` backend argv | O (proved) | Pin the registry on the command line and override script settings through `npm_config_*` env vars, which beat project config. Stop npm resolving the package from the project tree. Prove each against npm 12 with the fake registry repro before claiming it. If a vector cannot be closed, refuse when it is present |

### Security and correctness, medium

| ID | Problem | Where | Found by | Fix |
| --- | --- | --- | --- | --- |
| M1 | A repo or package picks the shim name, so it can shadow `git`, `node` or `sudo`. `--as gitx` loops forever | `install.rs` | F O | Reject `gitx`. Refuse a derived name that already resolves on PATH unless `--as` is given. Show the name in the install preflight. Write the absolute `current_exe()` into shims |
| M2 | Unset `HOME`, or an empty or relative `XDG_CACHE_HOME`, puts the cache or install root in the current directory, so a repo can ship a forged cache | `cache.rs`, `install.rs` discover | F O | Ignore empty or relative XDG values. Error when no home can be found |
| M3 | A symlinked `gitx.toml` is followed and read without a limit. It leaks file contents into errors and can exhaust memory | `manifest.rs` `from_path` | O | Require a regular file under the root and read at most 64 KiB |
| M4 | The snapshot is renamed into place before its `.complete` marker exists, so a concurrent run can delete a snapshot another process is using. Stale `.fetch-*` dirs are never swept | `git.rs` `checkout_commit` | F G D S | Write the marker atomically before publishing. Treat a lost rename race as success after revalidating. Never delete a directory that another process may be publishing |
| M5 | A short commit prefix is resolved only against the cache, so a planted directory wins, and a fresh run with a prefix always fails | `git.rs` cache lookup, `source.rs` | F G | Accept full 40-hex commit pins only, with a clear error. Update the README examples |
| M6 | One corrupt or stray record breaks `list`, `update --all` and `search`. Install can write a record the reader rejects | `install.rs` `read_records`, `manifest.rs` | F D O S | Skip bad records with a note. Validate `description` and `[metadata]` in the manifest and call `validate_record` before writing |
| M7 | `remove` deletes any file at `bin/<name>`, even one gitx did not write | `install.rs` `remove` | D (proved) | Delete only a generated shim. Otherwise refuse |
| M8 | A deleted shim cannot be repaired. `update` errors and `install` refuses | `install.rs` `update_one` | D (proved) | Treat a missing shim as out of sync so `update` recreates it. Write the shim before the record on install |
| M9 | Providers cut to `limit` before ranking, so exact matches disappear | `search.rs`, providers | F (proved) | Providers return all matches, rank once, then truncate |
| M10 | One old version with odd `engines`, `scripts` or dependency shapes makes the whole packument unreadable (lodash, qs, jsdom) | `npm.rs` decode | F (proved) | Decode versions lazily and parse only the selected one. Make those fields lenient |
| M11 | The annotated tag fallback compares the tag object with the peeled commit | `git.rs` fetch fallback | F G (proved) | Compare `FETCH_HEAD^{commit}` |
| M12 | Source parsing: relative `../x.git` remotes break, a local `x.git` dir is treated as a remote, a bare name matches a cwd path, and a trailing `@` or `#` ends up inside the URL | `source.rs` | F G S (proved) | Canonicalise local remotes. An existing directory is local. Bare names are npm unless they start with `./`, `../` or `/`. Reject empty refs |
| M13 | `inspect --format json` reports a `resolvedCommit` when resolution failed | `inspect.rs` | F G (proved) | Only set it from a successful checkout |
| M14 | `gitx list \| head -1` panics on the broken pipe | `cli.rs` output | D (proved) | Treat `BrokenPipe` on stdout as success |
| M15 | The cache creates directories before validating symlinks, so it can create dirs outside the root. `cache list` and `cache remove` create the tree | `cache.rs` | D S (proved) | Validate before creating. Read-only commands never create |
| M16 | A non-file version cache entry is a hard error rather than a discarded entry | `npm.rs` cache reads | S (proved) | Treat any read failure as a cache miss and discard |
| M17 | Bidi and zero-width characters pass the terminal escaping and manifest validation | `display.rs`, `manifest.rs` | F O (proved) | Escape and reject Unicode format characters |
| M18 | `exists_on_path` returns true for files that are not executable | `toolchain.rs` | S (proved) | Check the executable bit on Unix |

### Speed

| ID | Problem | Found by | Fix |
| --- | --- | --- | --- |
| P1 | Stopping the spinner waits up to 90 ms, about 80 ms on every git call (42 ms against 120 ms on a cached preview) | F (proved) | Wake the worker with a channel and only draw after a short delay |
| P2 | Remote search waits for local providers, then runs in two chunks of four | F | Start remote work first, join once, no chunking |
| P3 | The npm metadata cache is write-only and fsynced on every run | F G D S | Delete it. Resolve tags through the full version document (S2). Drop `sync_all` on cache files |
| P4 | A new HTTP client per request | F G D S | One shared client per timeout profile |
| P5 | The package scan and compatibility check run two or three times per package, and host detection rereads `/etc/os-release` | D F S | Compute once per package and once per process |
| P6 | Cache search parses every version file and prints whole descriptions | G (proved) | Cap descriptions in the list view. Skip files that cannot match by name before parsing |
| P7 | The ref and remote are validated twice and a fresh run spawns 8 git processes | F | Validate once and drop the extra spawns |
| P8 | `install --as <existing>` resolves and fetches before saying it is already installed | F | Check the name first |

### Structure

| ID | Problem | Fix |
| --- | --- | --- |
| T1 | Every module is `pub mod`, so rustc cannot see dead code | Make modules private to the crate apart from what `main.rs` needs, then delete what the compiler reports (`ensure_tarball` stays only if S4 uses it) |
| T2 | Three preflight renderers and risk worked out by matching warning text | One typed preflight model with `Warning { severity, kind, text }`, built once and rendered by one function for run, exec, inspect, install and update |
| T3 | Duplicated helpers: two root validators, three `name@version` splitters, two `shell_quote`, two hex encoders, two `unix_now`, two `display_list`, string install kinds | One of each, a `Kind` enum |
| T4 | `npm.rs` 1.9k, `install.rs` 1.3k, `cache.rs` 1.1k lines mixing several jobs. Copy-pasted local and forge adapters | Split into `npm/`, `install/`, `cache/` submodules by concern. Table-driven local adapters and one forge search |

### Tests

Add fixtures that the current suite lacks and that guard the bugs above: two
refs with the same tail, an annotated tag through the fallback, an abbreviated
packument with `hasInstallScript`, a corrupt record beside a healthy one, an
exact search match beyond a provider's limit, and git install of a tool with
warnings without `--yes`. The git tests must fail rather than silently pass
when git is missing.

## Deferred

| Problem | Found by | Reason |
| --- | --- | --- |
| Cached snapshots are run in place and can rewrite themselves after the pin. A Git shim then reruns the changed code with `--yes` | O, cross-review F G (Opus `fx/selfmod`: the tool rewrites `index.js` on its first run and the second run prints the mutated payload) | Making snapshots read-only or running from a copy changes what tools may do at runtime. Needs a product decision |
| The npm half of the pin is not checked at run time. An npm shim runs `gitx exec <name>@<version> --yes` and npm fetches that version again, so a registry or `GITX_NPM_REGISTRY` mirror that serves a different tarball for the same version runs without a prompt once npm no longer has the old copy in its npx cache. `update` now catches a changed integrity, a shim run does not | cross-review F (fake registry `sbx/npm/mut`: the same `xr-probe@1.0.0` swapped for a tarball with a new postinstall, rechecked in the fix round: the shim ran the swapped code after the npx cache was cleared) | Needs the backend to run the verified tarball, deferred below. Help text and docs no longer call the pin immutable and say what the shim trusts |
| The repo's own `[permissions]` decide whether gitx asks. First-run consent per commit | O | Product decision about the consent model |
| Run the verified tarball instead of letting npm fetch, so the exact version cache cannot drift | O G | Backend redesign. S4 closes the proved vectors first |
| Fork-only commits presented as `owner/repo` | O | Needs network to verify, GitHub-specific |
| SHA-256 repositories | S | No users yet |
| `cache import` should work offline from the npm cache alone | D | Feature gap, not a defect |
| Windows `.cmd` shims in `exists_on_path`, `doctor` in parallel | S D | Cannot test Windows here, `doctor` is rare |
| Remote search reads one page of 50 from GitHub and GitLab, so an exact match ranked past 50 by the forge never reaches GitX's ranking | cross-review | Paging costs extra requests on every search and needs a rate-limit budget |
| `bunx` cannot be pinned to the inspected registry: it reuses `$TMPDIR/bunx-<uid>-<name>@<version>` from any earlier run, and `~/.bunfig.toml` scopes beat `BUN_CONFIG_REGISTRY` | cross-review G, proved in the fix round | `--backend bun` is refused until bunx can be pointed at a GitX-owned install dir and registry |

## Dropped

| Claim | Reason |
| --- | --- |
| `--strict-allow-scripts` missing on old npm (F, read only) | Folded into S4, which checks the npm version it runs against |
