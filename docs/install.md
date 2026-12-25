# Install, update and remove Nodget

Nodget is one program with no installer. It needs no administrator rights.

| Computer | File |
| --- | --- |
| Linux, Intel or AMD | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux, ARM | `aarch64-unknown-linux-gnu.tar.gz` |
| Mac with an M chip | `aarch64-apple-darwin.tar.gz` |
| Mac with an Intel chip | `x86_64-apple-darwin.tar.gz` |
| Windows, Intel or AMD | `x86_64-pc-windows-msvc.zip` |
| Windows, ARM | `aarch64-pc-windows-msvc.zip` |

Linux needs glibc 2.34 or newer, which Ubuntu 22.04, Debian 12 and Red Hat
Enterprise Linux 9 have. These files do not start on Alpine.

## Linux and macOS

```bash
version=0.5.0
target=x86_64-unknown-linux-gnu   # from the table
from=https://github.com/semyonfox/nodget/releases/download/v$version
curl -fLO $from/nodget-v$version-$target.tar.gz
curl -fLO $from/SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS   # on a Mac: shasum -a 256 -c --ignore-missing SHA256SUMS
tar xzf nodget-v$version-$target.tar.gz
mkdir -p ~/.local/bin
install -m 755 nodget-v$version-$target/nodget ~/.local/bin/nodget
nodget doctor
```

`~/.local/bin` has to be on your `PATH`, and so does `~/.nodget/bin`, where
installed tools go.

**On a Mac, download with `curl` as above, not with a browser.** Nodget is not
signed with an Apple certificate. A browser marks what it downloads, and macOS
then refuses to open it. If you did use a browser, check the checksum first
and then take the mark off:

```bash
xattr -d com.apple.quarantine ~/.local/bin/nodget
```

## Windows

In PowerShell:

```powershell
$version = "0.5.0"
$target = "x86_64-pc-windows-msvc"   # from the table
$from = "https://github.com/semyonfox/nodget/releases/download/v$version"
curl.exe -fLO "$from/nodget-v$version-$target.zip"
curl.exe -fLO "$from/SHA256SUMS"
(Get-FileHash "nodget-v$version-$target.zip").Hash.ToLower()   # must be in SHA256SUMS
Select-String $target SHA256SUMS
Expand-Archive "nodget-v$version-$target.zip" .
mkdir -Force ~/.local/bin | Out-Null
copy "nodget-v$version-$target/nodget.exe" ~/.local/bin/
~/.local/bin/nodget.exe doctor
```

Add `%USERPROFILE%\.local\bin` and `%USERPROFILE%\.nodget\bin` to your `PATH`.

Nodget is not signed for Windows either. SmartScreen can say it does not know
the program, and Windows with Smart App Control on can block it.

## Check where a file was built

```bash
gh attestation verify nodget-v0.5.0-x86_64-unknown-linux-gnu.tar.gz --repo semyonfox/nodget
```

Every archive also has the licences of what is inside, a CycloneDX parts list
and the commit it came from.

## Update

Do the same again with the new version. Installed tools and approvals stay.

## Coming from GitX 0.4

Nodget is GitX with a new name. It keeps its files in new folders and does not
read the old ones, so nothing carries over by itself. Your old commands go on
working until you remove them.

1. Write down what you have, and remove it. `list` shows the source and version
   to install again:

   ```bash
   gitx list
   gitx remove NAME
   ```

2. Install Nodget as above. Put `~/.nodget/bin` on your `PATH` in place of
   `~/.gitx/bin`.
3. Install each tool again. Nodget asks you about each one, because 0.4 kept no
   approvals:

   ```bash
   nodget install npm:cowsay@1.5.0
   ```

4. If you had `~/.config/gitx/catalogs.toml`, copy it to `~/.config/nodget/`.
5. Delete the old program and its folders. Use `cargo uninstall gitx` instead of
   the last path if you built it with Cargo:

   ```bash
   rm -rf ~/.gitx ~/.cache/gitx ~/.config/gitx ~/.local/bin/gitx
   ```

Two more names changed. A repository that describes its own tool needs
`nodget.toml` in place of `gitx.toml`, and settings that began with `GITX_` now
begin with `NODGET_`.

On Windows, 0.4 could not install tools, so only steps 2, 4 and 5 apply.

## Go back

Put the older program in the same place. GitX 0.4 keeps to its own folders, so
you can also install it again next to Nodget.

## Remove

Linux and macOS:

```bash
chmod -R u+w ~/.nodget 2>/dev/null; rm -rf ~/.nodget ~/.cache/nodget ~/.config/nodget ~/.local/bin/nodget
```

Windows:

```powershell
Remove-Item -Recurse -Force ~/.nodget, ~/.cache/nodget, ~/.config/nodget, ~/.local/bin/nodget.exe -ErrorAction SilentlyContinue
```

This also removes every tool Nodget installed. What Homebrew, winget or your
system's package manager installed stays with them.
