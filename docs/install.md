# Install, update and remove GitX

GitX is one program with no installer. It needs no administrator rights.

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
from=https://github.com/semyonfox/gitx/releases/download/v$version
curl -fLO $from/gitx-v$version-$target.tar.gz
curl -fLO $from/SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS   # on a Mac: shasum -a 256 -c --ignore-missing SHA256SUMS
tar xzf gitx-v$version-$target.tar.gz
mkdir -p ~/.local/bin
install -m 755 gitx-v$version-$target/gitx ~/.local/bin/gitx
gitx doctor
```

`~/.local/bin` has to be on your `PATH`, and so does `~/.gitx/bin`, where
installed tools go.

**On a Mac, download with `curl` as above, not with a browser.** GitX is not
signed with an Apple certificate. A browser marks what it downloads, and macOS
then refuses to open it. If you did use a browser, check the checksum first
and then take the mark off:

```bash
xattr -d com.apple.quarantine ~/.local/bin/gitx
```

## Windows

In PowerShell:

```powershell
$version = "0.5.0"
$target = "x86_64-pc-windows-msvc"   # from the table
$from = "https://github.com/semyonfox/gitx/releases/download/v$version"
curl.exe -fLO "$from/gitx-v$version-$target.zip"
curl.exe -fLO "$from/SHA256SUMS"
(Get-FileHash "gitx-v$version-$target.zip").Hash.ToLower()   # must be in SHA256SUMS
Select-String $target SHA256SUMS
Expand-Archive "gitx-v$version-$target.zip" .
mkdir -Force ~/.local/bin | Out-Null
copy "gitx-v$version-$target/gitx.exe" ~/.local/bin/
~/.local/bin/gitx.exe doctor
```

Add `%USERPROFILE%\.local\bin` and `%USERPROFILE%\.gitx\bin` to your `PATH`.

GitX is not signed for Windows either. SmartScreen can say it does not know
the program, and Windows with Smart App Control on can block it.

## Check where a file was built

```bash
gh attestation verify gitx-v0.5.0-x86_64-unknown-linux-gnu.tar.gz --repo semyonfox/gitx
```

Every archive also has the licences of what is inside, a CycloneDX parts list
and the commit it came from.

## Update

Do the same again with the new version. Installed tools and approvals stay.

## Go back

Put the older program in the same place. To go from 0.5 to 0.4, first remove
your tools with `gitx remove NAME`, because 0.4 cannot start what 0.5 installed.
Then put 0.4 back and install them again.

## Remove

Linux and macOS:

```bash
chmod -R u+w ~/.gitx 2>/dev/null; rm -rf ~/.gitx ~/.cache/gitx ~/.config/gitx ~/.local/bin/gitx
```

Windows:

```powershell
Remove-Item -Recurse -Force ~/.gitx, ~/.cache/gitx, ~/.config/gitx, ~/.local/bin/gitx.exe -ErrorAction SilentlyContinue
```

This also removes every tool GitX installed. What Homebrew, winget or your
system's package manager installed stays with them.
