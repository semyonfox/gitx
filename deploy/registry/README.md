# Host a GitX registry

One program holds the registry, the website and the npm cache. nginx in front
keeps copies of files, so most requests never reach it. Nothing here is public
until you put an address with TLS in front.

You need Docker with Compose and a Linux `gitx` binary. Everything lives in
one folder:

| Path | Holds | Back it up |
| --- | --- | --- |
| `data/registry.toml` | settings | yes |
| `data/registry.sqlite` | accounts, releases, reports, audits | yes, with `gitx registry backup` |
| `data/signing.key` | the key every release is signed with | yes, and keep a copy somewhere else |
| `data/files/` | package files | yes |
| `data/lists/` | npm's lists, fetched again when missing | no |
| `gitx` | the program | keep the previous one too |

## Set up

```bash
mkdir registry && cd registry
cp /path/to/gitx/deploy/registry/{compose.yaml,nginx.conf} .
cp /path/to/linux/gitx ./gitx
./gitx registry init ./data --owner yourname --listen 0.0.0.0:4873 --url http://127.0.0.1:4880
sed -i 's/^behind_proxy = .*/behind_proxy = true/' data/registry.toml
printf 'GITX_USER=%s:%s\nPORT=4880\n' "$(id -u)" "$(id -g)" > .env
docker compose up -d
curl --retry 5 --retry-all-errors -fsS http://127.0.0.1:4880/-/gitx/status
```

`init` prints your account key once. Put it in a password manager.
`behind_proxy` makes the registry believe the visitor address nginx passes on.
Leave it off when people reach the registry's own port, or they could pretend
to be someone else when it slows them down.

The folder's name becomes the Docker project's name. For another port change
`PORT` here and `url` in `data/registry.toml`.

Point a client at it:

```bash
npm config set registry http://127.0.0.1:4880/     # npm, pnpm, Yarn and Bun
gitx login http://127.0.0.1:4880                   # publish and private packages
gitx rules set shared-cache http://127.0.0.1:4880  # only the npm cache
```

## Try it

Publish a small package from its folder, then use it as somebody else.

```bash
./gitx registry invite ./data reader    # prints the key for a second account
gitx publish --public                   # as you, it becomes @yourname/<package>
gitx run gitx:yourname/hello            # as anyone, asks before the first run
```

A person says yes at a terminal, once for each version. A program that has no
terminal gets exit code 10 and the `gitx approve` command to show to someone.

## Settings

In `data/registry.toml`. An unknown name stops the start, so a typo is noticed.
Restart after a change.

| Setting | Meaning |
| --- | --- |
| `url` | The address people use. Links and file addresses are built from it |
| `open` | Anyone can make an account. Otherwise use `gitx registry invite` |
| `private` | Every read needs an account |
| `npm` | Where missing packages come from. Remove it to serve only your own |
| `npm_changes` | npm's list of changes, which keeps saved lists right |
| `file_limit_mb` | Largest package file, 100 unless you change it |
| `contact` | Who answers reports, shown on every page |
| `scanner` | A program that gets the path of each new package. A failure holds the release |
| `purge` | A program that gets the addresses a CDN has to forget |
| `ci_issuers` | CI systems that may publish without a saved token |
| `bucket` | Object storage for the files instead of `data/files` |

A package may unpack to 512 MB and is read in pieces, so that costs no memory.
The upload itself does. All uploads together take at most 576 MB, which fits
two of 100 MB, and the next one waits. Comparing with the release before takes
one more package file on top, one comparison at a time. Raise `mem_limit` in `compose.yaml` by
about seven times what you add to `file_limit_mb`.

Object storage takes the names of two environment variables, never the values:

```toml
[bucket]
endpoint = "https://s3.example.com"
name = "gitx"
region = "auto"
key_env = "BUCKET_KEY"
secret_env = "BUCKET_SECRET"
```

It gets ten seconds to begin an answer and may then go quiet for twenty. A slow
download that keeps moving has no limit. An upload needs 100 KB a second or
better. Past that the registry answers 502 and writes it to its log.

`docker compose --profile bucket up -d` starts a local one to try it with. It
reads its keys from `s3.json`.

## Names

Everybody publishes under their own `@name`. Two things need an administrator:

- **A scope that npm has too.** The first package in it hides npm's packages
  in that scope from everyone who installs through here, so a person has to
  agree. When npm does not answer, nothing is published. This only counts when
  `npm` is set. Packages of an administrator skip the question.
- **A name that looks like a well known one, or like an older package here.**
  Public releases wait until somebody lets one out. A private package with such
  a name stays private.

Authors ask with a report. Answer it at `/-/desk` with "Allow this name", or
write the scope or package under "Names and accounts".

## Public search list

`gitx search` reads a list of tools that any registry can hand out. Build it
with `tools/index/build.py` and put `index.jsonl.gz` in `data/`. It is picked
up without a restart.

## A CDN in front

Package files never change, so they may stay for a year. Lists ask again after
a short time. When a release is refused or blocked, or a package becomes
private, its files have to disappear at once: set `purge` to a small program that calls your CDN with the addresses
it gets as arguments. nginx here has no purge, so such a file can stay in
it for up to a day. Clear it at once with:

```bash
docker compose exec cache sh -c 'rm -rf /var/cache/nginx/gitx/*'
```

Send the visitor's address on in `X-Forwarded-For`, and never cache answers to
requests with `Authorization` or `Cookie`.

## Upgrade and roll back

```bash
cp gitx gitx.previous
cp /path/to/new/gitx gitx.new && mv gitx.new gitx
docker compose run --rm --no-deps registry gitx --version
docker compose up -d --force-recreate registry
curl --retry 5 --retry-all-errors -fsS http://127.0.0.1:4880/-/gitx/status
```

The third line starts the new program in the container while the old one still
serves. If it complains about GLIBC, use the release build, or one built on
Ubuntu 22.04 or older.

nginx keeps serving what it has while the registry restarts. To go back, move
`gitx.previous` over `gitx` and recreate again. Take a backup first when the
release notes mention the database. A new version updates the database by
itself, and the previous program then refuses to open it, so going back also
needs that backup.

## Back up and restore

```bash
./gitx registry backup ./data /backups/registry-2027-01-01
./gitx registry check /backups/registry-2027-01-01
```

This works while the registry runs. The copy is a complete registry folder, so
restoring is pointing at it: stop the registry, move `data` aside, copy the
backup to `data`, start it. Files in object storage are copied into the backup
folder too, so it needs room for all of them, and the restored registry uses
that folder until `bucket` is set again. npm's lists are not copied either. They are
fetched again when somebody asks, so npm has to answer the first time.

Without `signing.key` clients refuse the registry as a different one. Keep it
somewhere the server cannot delete.

## When something is wrong

| What you see | What to do |
| --- | --- |
| Status says `storage: false` | The disk is full or object storage does not answer |
| `502` for npm packages that were never used | npm does not answer. Everything used before still works, from the saved list after at most three seconds |
| `busy` or `429` | One address asks too often. Check `behind_proxy` if it is everyone |
| `409` while publishing | The package is private and was sent as public, or the other way round |
| A bad release | The desk at `/-/desk`: refuse or block it, then clear the caches in front |
| A lost account key | `gitx registry invite` makes a new account. Keys cannot be read back |
| Doubt about the files | `gitx registry check ./data` compares every file with its hash |
