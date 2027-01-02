# dokan

<p align="center">
  <img src="docs/dokan-logo.svg" alt="Dokan logo" width="180">
</p>

[![Latest release](https://img.shields.io/github/v/release/AtifChy/dokan?sort=semver)](https://github.com/AtifChy/dokan/releases/latest)
[![CI](https://github.com/AtifChy/dokan/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/AtifChy/dokan/actions/workflows/ci.yml)
[![Windows x64](https://img.shields.io/badge/Windows-x64-0078D4)](https://github.com/AtifChy/dokan/releases/latest)
[![Rust stable](https://img.shields.io/badge/Rust-stable-orange?logo=rust)](CONTRIBUTING.md#build-and-validate)
[![MIT license](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

Dokan is a Windows package manager written in Rust. It uses [Scoop](https://scoop.sh/)
manifests and buckets, so you can use familiar commands like `search`, `install`,
and `update` with many of the same packages.

![Dokan updating installed packages](docs/dokan-update.png)

## Install

See the [changelog](CHANGELOG.md) for recent changes.

Run this in PowerShell 5.1 or later. You don't need administrator rights.

```powershell
irm https://raw.githubusercontent.com/AtifChy/dokan/main/install.ps1 | iex
```

The installer checks the download against `SHA256SUMS`, adds Dokan to
`DOKAN_PATH`, and places `%DOKAN_PATH%` on your user `PATH` (as
`REG_EXPAND_SZ`). Open a new terminal and run `dokan --version`.

If Windows reports a missing `VCRUNTIME140.dll`, install Microsoft's
[x64 Visual C++ Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe).

You can also download the Windows x64 ZIP from [GitHub Releases](https://github.com/AtifChy/dokan/releases).
Keep `dokan.exe` and `dokan-shim.exe` in the same directory. The executables are
unsigned, so Windows SmartScreen may warn on first run.

To install a specific release with the PowerShell installer:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/AtifChy/dokan/main/install.ps1))) -Version 0.1.0-rc6
```

The default installer selects the latest stable release. To try a published
release candidate, pass its full version (including `-rc1`, for example).

See [`install.ps1`](install.ps1) for options such as `-Root`, `-NoPath`, and
`-Uninstall`. Uninstalling Dokan itself keeps your packages and saved data.

## Try it

Run `dokan list` or `dokan status` right after installation. If you have no
local or global apps, both commands print `No apps installed`. They leave
the fresh installation directory unchanged.

A bucket is a collection of package manifests. The first `dokan install` adds
Scoop's `main` bucket automatically when no buckets are registered. You can also
add it explicitly before searching:

```powershell
dokan install ripgrep
dokan search git
dokan list
```

`dokan update` refreshes buckets and lists available updates. Use
`dokan update ripgrep` to update one package or `dokan update --all` to apply
available updates. Run `dokan --help` or `dokan install --help` for options.

`dokan checkup` shows deferred cleanup by app and scope. The table counts
old generations (including a pending restore) and temporary update workspaces
against the retry limits of 3 and 4. **Pending retry** means Dokan recorded
unfinished work. It does not mean the app is still running. `dokan checkup`
and bare `dokan cleanup` are read-only.

Close the app and run `dokan cleanup APP` to retry and remove that app's
inactive versions. For global apps, add `--global` in an elevated terminal.
Use `--all` only to clean every app in the selected scope. A subsequent package
update also retries deferred work before enforcing the limits.

## Configure bucket updates, downloads and progress

Dokan normally waits 15 minutes between refreshes of the same Git bucket,
updates up to four buckets at once, and allows up to ten active download
requests. Eligible files larger than 10 MiB are split into at most five ranges.
To change these settings:

```powershell
dokan config bucket_update_interval 30
dokan config bucket_update_workers 2
dokan config download_max_active_files 6
dokan config download_max_segments 3
dokan config --effective
```

`bucket_update_interval` accepts 0 to 10080 minutes. Use `0` to refresh every
time or `dokan update --force` to bypass the wait once. `bucket_update_workers`
accepts 1 to 32 workers. `download_max_active_files` accepts 1 to 64 active HTTP
requests. Each range request for a split file counts toward this limit.
Concurrent requests to a single host remain capped at five.
`download_max_segments` accepts 1 to 16 parts per split file. Use `1` to disable
range splitting.

By default, Dokan leaves one blank line between `::` progress sections.
Run `dokan config header_gap false` to remove it or `dokan config header_gap true`
to bring it back. This setting leaves table spacing unchanged.

By default, Dokan stores its managed `PATH` entries (`bin`, `shims`, and package
`env_add_path` directories) in `DOKAN_PATH` (user scope) and `DOKAN_GLOBAL_PATH`
(global scope), keeping only `%DOKAN_PATH%` or `%DOKAN_GLOBAL_PATH%` in `PATH`.
Run `dokan config use_dokan_path false` to write entries directly to `PATH` or
`dokan config use_dokan_path true` to restore the default. Run
`dokan reset --all` to migrate existing packages' owned `PATH` entries to the
configured mode and remove legacy auto-generated `env_add_path` shims.

Run `dokan config` to list saved settings or `dokan config bucket_update_workers`
to read one. `dokan config rm bucket_update_workers` restores the default.
Use `--json` for scripts, `--default` for built-in values and `--path` to find
`config.json` under the selected Dokan root. Reading settings leaves a fresh
root unchanged.

`dokan export --config` includes saved preferences in a Scoopfile.
`dokan import` accepts a local path or HTTP(S) URL. It reads up to 16 MiB,
follows at most five redirects and merges supported settings before processing
buckets and apps. Only import trusted Scoopfiles. Package scripts can run during
installation. Bucket apps use the current recipe, as in Scoop. For Scoop's
`<auto-generated>` entries, Dokan looks up `APP@VERSION` in bucket Git history.
Import fails for that entry if the version is unavailable.
Unknown settings stay local to their original file.

## Update Dokan

For copies installed by `install.ps1`, use:

```powershell
dokan self-update --check
dokan self-update
```

The default channel is stable. Add `--prerelease` to include release candidates
or `--force` to reinstall an equal version. Neither option permits downgrades.
Package updates never update Dokan automatically.

In an interactive terminal, `self-update` uses the same download bar and version
rows as package updates. Redirecting stdout or stderr hides the live display
and keeps the plain result on stdout.

Self-update checks the running copy against `bin/installed.json`. If you have
multiple copies, use `Get-Command dokan -All` and run the intended executable
by its full path. For older versions without this command, rerun the installer.
Cargo builds and manually unpacked ZIPs must be updated separately.

The next self-update cleans up verified backups. Run `dokan self-update --recover`
to do this offline before reinstalling or uninstalling, or to recover from an
interruption. See [self-update recovery](docs/recovery.md#dokan-self-update).

## Scoop compatibility

Dokan supports local manifests and Git buckets, resolves dependencies, and
handles common Scoop recipe features such as PowerShell hooks, command shims,
and persistent data. You can inspect a local manifest with
`dokan info .\app.json` without running its scripts or downloading its files.

Native shims forward standard input, output and error and return the program's
exit code. They avoid passing extra pipe handles to background processes.
Windows GUI programs launch without opening a console window.

For extensionless commands such as `git-filter-repo`, Dokan recognizes the
first line `#!/usr/bin/env python3` or `#!/usr/bin/python3`. You can install
these packages without Python. When you run the command, the shim looks for
`python3.exe` and then `python.exe` on `PATH`. You can add Python 3 to `PATH`
later without reinstalling the package.

If multiple packages provide a command, run `dokan shim alter NAME` to choose
one. Use `dokan shim alter NAME --provider APP` in scripts.

After upgrading Dokan, use `dokan update APP --force` to regenerate an installed
package's shims. For an existing custom shim, remove it and add it again.

To install packages machine-wide, run `dokan install -g APP` from an elevated
terminal. Global packages live in `%ProgramData%\dokan` (override with
`DOKAN_GLOBAL_ROOT`), use the machine `PATH` and environment, and keep their own
download cache. Read-only commands such as `dokan list`, `dokan prefix`, and
`dokan status` include global packages without requiring elevation.

`dokan install APP@VERSION` requires a matching recipe in bucket Git history.
Dokan cannot generate missing versions from an `autoupdate` template.
See the [implementation checklist](TODO.md) for command and recipe support, the
[PowerShell guide](docs/powershell.md) for hook behavior, and the
[integration guide](docs/common-recipe-integrations.md) for shortcuts and modules.

## Shell completions

In PowerShell, generate and load the script:

```powershell
dokan completions powershell | Set-Content -Encoding UTF8 .\dokan-completions.ps1
. .\dokan-completions.ps1
```

In Nushell, run these as separate commands:

```nu
dokan completions nushell | save dokan-completions.nu
use ./dokan-completions.nu *
```

To load completions on startup, save the script somewhere permanent and put the
load command in your PowerShell profile or Nushell `config.nu`. Regenerate the
script after upgrading Dokan.

## Build from source

Build on Windows with current stable Rust:

```powershell
cargo build -p dokan-cli -p dokan-shim --release --locked
```

Run `.\target\release\dokan.exe --help` to try the build. See
[Contributing](CONTRIBUTING.md) for project checks and
[Architecture](ARCHITECTURE.md) for how the engine fits together.
