# Architecture

Dokan is a Windows package manager built as a Rust workspace. The CLI owns
argument parsing, command orchestration, root selection, logging setup, and
terminal output. The core library owns package and bucket operations behind
explicit APIs. The standalone shim launches installed commands without linking
the package engine.

## Workspace

```mermaid
flowchart LR
    User[CLI user] --> CLI[dokan-cli]
    CLI --> Core[dokan-core]
    Core --> Sources[Local manifests and registered buckets]
    Sources --> Search[Search metadata cache]
    Sources --> Graph[Dependency resolution]
    Graph --> Transfer[Bounded HTTP transfers and verification]
    Transfer --> Cache[Checked artifact cache]
    Cache --> Stage[Private extraction staging]
    Stage --> State[Journaled package generations]
    State --> Shim[dokan-shim launcher]
    Core --> Terminal[dokan-terminal events]
    Terminal --> CLI
```

The workspace has four crates:

| Crate | Responsibility |
| --- | --- |
| `dokan-cli` | Clap commands, root/config selection, runtime setup, logging, terminal event adaptation, and exit/output policy |
| `dokan-core` | Manifest and bucket APIs, source refresh orchestration, search, dependency resolution, downloads, verification, cache, extraction, process/PowerShell execution, installation, updates, available-update checks, shim inspection and resolution, Scoopfile export/import planning, and recovery |
| `dokan-terminal` | Progress display, captured output, summaries, and coordinated tracing output |
| `dokan-shim` | Small Windows command launcher and its shared sidecar format. Native targets use absolute paths. The reserved `:python3` target resolves Python on `PATH` at launch. |

The dependency direction is `dokan-cli` to `dokan-core`. The core does not depend
on Clap, print output, select global configuration, or create an async runtime.
Callers provide roots, runtimes, executables, options, and cancellation tokens.
Blocking filesystem, cache, and extraction work runs on caller-bounded workers.

## Package operation

The CLI invokes `BucketStore::refresh_sources` when a command requires updated
sources, then passes the returned repository and explicit package requests to
the core. The core loads
recipes, resolves a bounded dependency graph, and creates operation inputs. A
portable installation downloads and verifies every required artifact before
staging ready package closures. Independent closures can proceed when another
fails.

Artifacts use bounded HTTP(S) transfers and explicit verification outcomes.
Checked artifacts can be shared by digest in a private cache. Missing-hash,
nightly, and explicitly skipped artifacts remain unverified and bypass checked
cache reuse. Staging uses native decoders and private output paths. It validates
archive entries, output paths, collisions, and configured resource limits before
activation.

The current native staging backends cover ZIP/ZIP64, TAR and compressed streams,
7z, CAB, MSI, Inno user-file payloads, static NSIS LZMA payloads and plain files.
The 7-Zip route also recognizes selected PE wrappers for ZIP, CAB and 7z.
Each backend has its own format and resource limits.
Extraction does not run installer programs or recipe scripts.

## Sources and search

`BucketStore` persists ordered registrations under the selected root. It manages
Git buckets through git2 and can register local directories by reference.
Mutations use writer leases and journaled add/remove publication. Refresh updates
managed checkouts in place, uses bounded workers, and keeps successful source
results available when another bucket fails. Dirty, detached, or divergent
checkouts are rejected rather than reset.

Search reads only package names, descriptions, and supported binary metadata. It
does not validate install recipes or execute hooks. The optional per-bucket
flat CRC-checked postcard index is rebuildable metadata, separate from authoritative
installation records. `BucketStore::refresh_sources` coordinates filtering, managed sync, repository
assembly, cancellation cutoffs, and sequential search-index maintenance behind
typed observer events. The CLI adapts those events to terminal progress and
diagnostics.

## Configuration

The CLI selects the user root and passes it to `dokan_core::config::ConfigStore`.
The store reads a bounded `config.json` and serializes read-modify-write operations
under a writer lock. It syncs a temporary file before replacing the original.
Missing files mean no overrides. Edits retain unknown JSON fields, while the
typed configuration exposes only supported settings to commands, Scoopfiles and
hook contexts. The CLI resolves defaults, applies bucket refresh and download
settings to operation options, and applies `--force` when building refresh
options. Global package operations use the same user preferences.

## Installation state and recovery

The CLI selects the root via the core's explicit opt-in default resolvers:
`resolve_default_root` checks `--root`, `DOKAN_ROOT`, `%LOCALAPPDATA%\dokan`,
then `%USERPROFILE%\.dokan`, and `resolve_default_global_root` checks
`DOKAN_GLOBAL_ROOT`, then `%ProgramData%\dokan`. `BucketStore` and
`InstallStore` never call these resolvers or read environment variables
implicitly. The root contains buckets,
installed packages, shims, saved data, operation state, cache data, temporary
work, and the bootstrap executables in `bin`. Authoritative registries sit at
the top of `state` (`state/buckets.json` and `state/shims.json`), while
internal runtime files are grouped per owner under `state/buckets`
(`buckets.lock`, `transactions/`) and `state/install` (`locks/`, `journals/`,
`launchers/`, `transactions/`, `workspaces/`). The core owns the package
namespaces. `install.ps1` and the explicit self-updater share `bin`. Package versions are
metadata, not path components.

The CLI passes the running executable path and compiled version to
`dokan_core::self_update`. The updater verifies the bootstrap marker and
both executable digests. It selects official GitHub releases, checks the ZIP
against `SHA256SUMS` and verifies the staged CLI version before activation.
Checksums come from the same release and provide no independent publisher
authentication. The installer and updater serialize changes to existing
installations with an exclusive, delete-on-close file in `bin`.

Installation storage is initialized on demand. A missing root or one containing
only bootstrap files or bucket data has an empty local inventory. The core
checks for conflicting package paths before reporting an absent store.
`InstallStore::open_if_initialized` validates an existing layout without
creating directories. `InstallStore::has_install_state` and
`InstallStore::shims_dir` let callers check or locate package namespaces without
hardcoding layout directory names. Operations such as `list` still lock and
recover an established store. Read-only inventory queries skip recovery and take
shared locks when present. The CLI combines local and global results before
deciding whether to report an empty inventory.

Each package has generations under `apps/<name>`. A verified `current` link
selects the active payload. Installed records retain the validated recipe,
source, architecture, dependency identities, and owned integrations. Shims,
environment changes, persistence links, shortcuts, and PowerShell modules are
published with ownership checks. `install::shim_query` owns read-only shim
inspection, target and script-interpreter resolution, and Windows argument
quoting. `dokan_core::scoopfile` owns Scoopfile JSON models, bounded
UTF-8/UTF-16 decoding, export building, and import batch planning.

Mutations record intent before changing active state. Recovery resumes or rolls
back recorded filesystem and integration work without rerunning recipe scripts.
An operation lease protects a package lifecycle; short writer leases protect
state publication. Recovery cannot reverse arbitrary external effects made by a
script, and power-loss durability is not guaranteed.

Updates prepare a replacement generation while the old one remains available.
`check_available_updates` owns read-only version comparison, held-package
reporting, and nightly/stable channel rules. The operation revalidates installed
state and owned integrations before running hooks and publishing the
replacement. Inactive generations can be removed with `cleanup`. Historical
`APP@VERSION` downloads and installs read bounded registered Git history
(progressively deepening shallow HTTPS buckets within 10,000 commits), retain
the commit's bucket assets, and can replace an installed version that is not
locally retained.

### Global scope

Global installations use a second self-contained `InstallStore` at
`%ProgramData%\dokan` (overridable with `DOKAN_GLOBAL_ROOT`) while still
resolving recipes from the user root's bucket registry. The CLI requires an
already-elevated terminal for global mutations and does not relaunch via UAC.
The core protects newly created global roots with a DACL granting SYSTEM and
Administrators full control and Users read/execute, refuses existing roots owned
by untrusted principals or writable by non-admins, and applies an inheritable
Users modify ACE on global `persist/<app>` directories. Global lifecycle options
target `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`,
the all-users Start Menu, and `<global root>\modules`. Read-only commands merge
global packages without requiring elevation.

## PowerShell and command execution

The core supervises explicitly selected Windows PowerShell or PowerShell 7
processes. A private local control pipe carries phase requests, bounded snapshots,
and typed helper events; stdout and stderr remain captured process output. One
session serves a package install, update, or removal operation.

All six Scoop script phases are connected to installation and removal. Supported
native installer/uninstaller files run before their manifest scripts. Recipe
integrations are validated and journaled by Rust. Recovery never replays a
script. The implementation supports a tested Scoop subset, not complete Scoop
compatibility. See [PowerShell execution](docs/powershell.md) and
[common recipe integrations](docs/common-recipe-integrations.md) for details.

`run_process` supervises explicit Windows executables with bounded output,
timeouts, cancellation, and Job Object cleanup. Process execution and PowerShell
sessions use explicit executable paths and caller-supplied environments. The
core also exposes explicit opt-in discovery helpers
(`resolve_user_integration_targets`, `resolve_global_integration_targets`, and
`select_powershell_executable`) that callers may invoke directly without
making core stores or sessions read environment variables implicitly.

## Diagnostics and documentation

The core emits tracing events but does not configure a subscriber. The CLI owns
logging filters and output setup. `dokan-terminal` renders operation events;
read-only commands do not display mutation progress.

| Document | Purpose |
| --- | --- |
| [README](README.md) | Install and use Dokan |
| [Contributing](CONTRIBUTING.md) | Development setup and validation commands |
| [TODO](TODO.md) | Implemented behavior and remaining work |
| [PLAN](PLAN.md) | Order and acceptance criteria for remaining work |
| [Recovery](docs/recovery.md) | Process-crash recovery boundaries |
| [Manifest schema](docs/manifest-schema.md) | Pinned Scoop schema, tolerant vs strict validation, and field rules |
| [PowerShell](docs/powershell.md) | Hook sessions and execution behavior |
| [Recipe integrations](docs/common-recipe-integrations.md) | User-level integration destinations and ownership |
| [Rust review](RUST_REVIEW.md) | Dated engineering review snapshot |

Development storage formats can be rebuilt. Released-format migrations and
power-loss durability remain deferred. The active feature checklist and known
limitations are in [TODO.md](TODO.md).
