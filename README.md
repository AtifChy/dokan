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

The installer checks the download against `SHA256SUMS` and adds Dokan to your
user `PATH`. Open a new terminal and run `dokan --version`.

If Windows reports a missing `VCRUNTIME140.dll`, install Microsoft's
[x64 Visual C++ Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe).

You can also download the Windows x64 ZIP from [GitHub Releases](https://github.com/AtifChy/dokan/releases).
Keep `dokan.exe` and `dokan-shim.exe` in the same directory. The executables are
unsigned, so Windows SmartScreen may warn on first run.

To install a specific release with the PowerShell installer:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/AtifChy/dokan/main/install.ps1))) -Version 0.1.0-rc1
```

The default installer selects the latest stable release. To try a published
release candidate, pass its full version (including `-rc1`, for example).

See [`install.ps1`](install.ps1) for options such as `-Root`, `-NoPath`, and
`-Uninstall`. Uninstalling Dokan itself keeps your packages and saved data.

## Try it

Run `dokan list` or `dokan status` right after installation. If you have no
local or global apps, both commands print `No apps installed`. They leave
the fresh installation directory unchanged.

A bucket is a collection of package manifests. Add Scoop's `main` bucket and
install ripgrep from it:

```powershell
dokan bucket add main
dokan search ripgrep
dokan install main/ripgrep
dokan list
```

`dokan update` refreshes buckets and lists available updates. Use
`dokan update ripgrep` to update one package or `dokan update --all` to apply
available updates. Run `dokan --help` or `dokan install --help` for options.

## Scoop compatibility

Dokan supports local manifests and Git buckets, resolves dependencies, and
handles common Scoop recipe features such as PowerShell hooks, command shims,
and persistent data. You can inspect a local manifest with
`dokan info .\app.json` without running its scripts or downloading its files.

Native shims forward standard input, output and error and return the program's
exit code. They avoid passing extra pipe handles to background processes.
Windows GUI programs launch without opening a console window.

After upgrading Dokan, use `dokan update APP --force` to regenerate an installed
package's shims. For an existing custom shim, remove it and add it again.

To install packages machine-wide, run `dokan install -g APP` from an elevated
terminal. Global packages live in `%ProgramData%\dokan` (override with
`DOKAN_GLOBAL_ROOT`), use the machine `PATH` and environment, and keep their own
download cache. Read-only commands such as `dokan list`, `dokan prefix`, and
`dokan status` include global packages without requiring elevation.

Some Scoop recipes still require features Dokan doesn't support. Installing
historical package versions and Dokan self-update are unavailable.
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
