# Dokan

A Windows package manager in Rust, with package operations in `dokan-core`, a thin
Clap CLI in `dokan-cli` and a standalone native launcher in `dokan-shim`.

## Current functionality

```powershell
cargo run -p dokan-cli -- inspect --manifest .\app.json --json
```

Omit `--json` for readable output. Inspection reads a local manifest and never
executes scripts or downloads artifacts. The CLI also supports bucket management,
cached search, local/bucket `info` and `cat`, and portable `install`, `list`,
`prefix` and `uninstall`. Bare `update` refreshes managed buckets. Package updates,
self-update and other declared commands return an explicit unsupported-operation
error. There is no `plan` CLI command. Future CLI features remain guide-based so
the user can apply them manually.

Root selection uses `--root`, then `DOKAN_ROOT`, `%LOCALAPPDATA%\dokan`, and
`%USERPROFILE%\.dokan`. Buckets and installation state share that selected root.
Package prefixes are `<root>/apps/<name>/current`. Native commands live in
`<root>/shims`, and installation control files live in `<root>/.dokan`.

Canonical filesystem paths in text output and errors use `dunce` to display
ordinary Windows drive paths without the `\\?\` prefix. Original command operands
use native `.display()` without path simplification. Internal and machine-readable
source paths retain their original spelling. Long paths, device names and UNC
paths keep required namespace syntax. `dunce` adds no transitive dependencies or
build script and does no filesystem I/O during formatting.

The core library also supports explicitly registered local buckets, validated
bare/qualified package requests, and stable dependency-first graphs with cycle,
source-conflict, and resource-limit checks. Architecture-specific previews pair
URLs and optional hashes, preserve extraction settings, and report required
integration capabilities. The portable executor supports dependency-free recipes
with owned native EXE/COM `bin` entries. Dependency graph execution and other
integration actions remain pending even though the planner describes their requirements.

`BucketStore` now persists ordered registrations under an explicit caller-supplied
root. It registers external local directories by reference, or clones public
HTTPS/local Git sources using git2 without a Git executable. Managed buckets
support fast-forward refresh and removal, with protection for dirty, detached or
locally committed checkouts. Registry writes use an exclusive process lease and
atomic replacement. normal publication/removal failures attempt rollback.
Git transfer/tree budgets are explicit. Crash recovery and a transaction spanning
both registry and checkout remain pending. View the bundled known list with
`dokan bucket known`. Core callers explicitly refresh the derived search
index after source mutations. The CLI performs that orchestration.

New HTTPS clones request depth 1. Local-file clones retain full history because
libgit2's local transport does not support shallow fetches. Refresh fetches use
the existing shallow boundary and retain connecting commits so fast-forward
checks can work. Existing full-history buckets are not converted or discarded.
Historical manifest lookup and deliberate history expansion remain pending.

git2 uses bundled libgit2 with HTTPS enabled and needs a native C toolchain/zlib.
Windows HTTPS uses WinHTTP. SSH/libssh2 and vendored OpenSSL are disabled.
The core now searches modern, legacy and nested buckets through
`LocalRepository::search`. It decodes only names, opaque versions, descriptions
and binary filenames/stems/aliases, including architecture branches. Queries are
bounded case-insensitive Rust regexes. search never validates installation
recipes or runs hooks. Malformed JSON/read failures remain diagnostics alongside
valid results. Flat manifests win over nested names. nested ambiguity is an error.

`BucketStore::search_cached` uses redb (`std`) and postcard (`alloc`) for derived
per-bucket metadata under `search/<bucket>.redb`. Warm calls enumerate file
metadata but never open recipe files. Git tree diffs and size/modified/created
stamps select changed rows to parse. rows and indexed revision commit together.
`refresh_search_cache` explicitly reconciles one bucket, independently of other
registrations, and `remove_search_cache` removes only its owned database file.
Core bucket add/update do not implicitly index. The CLI calls those cache APIs
explicitly after source changes.

Corrupt caches rebuild. unavailable/busy caches warn through returned notices and
fall back to fresh metadata scans. Source I/O failures abort publication, and a
source change during indexing preserves the committed cache. The file-stamp
policy detects ordinary edits, not deliberate edits preserving size/timestamps.
Future installation must reread/validate source. One bounded reader accounts for
actual source bytes across indexing and fallback. Cache schema 2 rebuilds older
rows. its version is independent of inspection and artifact-plan report schemas.
redb has an 8 MiB page-cache budget per opened bucket, plus inventory/decoded
allocations. no total heap cap or performance claim is implied. Cache disk quota,
quarantine cleanup and immutable source generations remain pending.

Planning parses expected MD5, SHA-1, SHA-256, and SHA-512 digests into fixed-size
arrays using `hex`, checks their encoding/length, and retains contextual errors.
Bare hashes mean SHA-256. Inspection preserves the original strings. plan JSON
normalizes expected digests to `algorithm:lowercase_hex`.

`ArtifactVerifier` accepts byte chunks and verifies MD5, SHA-1, SHA-256, or SHA-512
using RustCrypto. Each instance borrows its plan requirement and enforces a caller
supplied byte limit. `finish()` returns a completed `Verified` result only after a
match, or retains the explicit unverified reason. `verify_reader()` checks a
blocking reader through EOF with a fixed 64 KiB buffer and contextual read errors.

The core `Downloader` now fetches HTTP(S) artifacts concurrently using one shared
Reqwest client, Tokio, and native TLS (Schannel on Windows). It bounds active
files/requests, requests per hostname, artifact counts, and body bytes. Each
transfer writes a unique temporary file while hashing, closes it before returning
a verified or explicitly unverified result, and retains independent successes
when another artifact fails. Manual redirects preserve the original local name,
reenter host budgets, reject HTTPS downgrades, and drop custom headers across
origins. Cancellation, timeouts, and system/disabled proxy selection are explicit.
Returned temporary files are deleted on owner drop. this is not a durable cache.
The caller supplies a Tokio runtime and private existing temporary directory.
The portable executor connects these transfers to installation. Standalone download
commands, retries/resume and segmentation remain unimplemented.
Default tests use loopback HTTP servers only.

`DownloadOptions::max_active_files` is the single global concurrency limit. the
redundant `max_active_requests` field has been removed. Each active file currently
has one HTTP request. Per-host limits remain separate and the default global
concurrency remains four.

`ArtifactCache` stores checked artifacts by algorithm and expected digest under an
explicit private root. Hits are reverified and returned as rewound read-only
handles. Publication copies into an owned temporary file, verifies and syncs it,
then persists without overwriting an existing entry. Refresh/bypass modes,
explicit eviction, shared process leases, and bounded orphan-partial recovery are
core APIs. Missing-hash/nightly/skipped artifacts bypass caching. no freshness
policy is implied for mutable URLs. Cache entries are rebuildable, not installed
state. File-content sync does not guarantee directory durability after power loss.

`stage_package()` accepts open files in plan order and reverifies them before
staging ZIP and plain-file payloads into an owned temporary directory. It applies
`extract_dir`/`extract_to` in archive order, rejects unsafe Windows paths, links,
case collisions and overwrites, and bounds metadata, input/output bytes, entries,
nodes and paths. Only Stored/Deflate classic ZIP with ASCII names is supported.
ZIP64, encrypted/split/self-extracting archives and additional archive backends
remain pending. Cancellation and failures clean up owned staging data on normal
unwinding. Cache and staging are blocking APIs: callers bound their workers and
keep roots/input bytes private and stable. No hooks, shims or activation run.

The combined regression downloads a ZIP, caches it, drops the original download,
stops the loopback server, reopens the cache and stages its payload offline.

`plan()` and dependency-graph `plans()` default to `VerificationPolicy::Check`.
Their `*_with_policy()` counterparts accept an explicit policy. Ordinary supplied
hashes require verification. missing hashes, exact case-insensitive `nightly`
versions, and `VerificationPolicy::Skip` carry distinct unverified reasons.
Nightly/skip bypass hash parsing and count checks. URL, filename, collision, and
extraction validation still apply. Each dependency uses its own version. These
are requirements for execution, not completed verification results. The core
accepts explicit verification policy. CLI flag mapping is in the manual reference.

Planning also uses `url` and `percent-encoding` to prepare HTTP(S) request URLs
and local download names. It honors `#/filename` overrides, removes request
fragments, decodes names once, and rejects Windows-reserved names and duplicate
destinations within a package. The initial policy supports ASCII basenames of
1–255 bytes. other source schemes, embedded credentials, and Unicode filenames
remain unsupported. These crates add IDNA/ICU dependencies. their cost is recorded
in Cargo.lock, with no performance claim implied.

Plan JSON uses schema version **3**, replacing each artifact's optional `hash`
with `verification`: either `mode: "verify"` with an expected digest, or
`mode: "unverified"` with a reason. It retains the original recipe URL and
structured `source.request_url` and `source.filename`.

## Portable installation core

`PortableInstaller` connects captured/local recipes to download, verification,
checked caching, ZIP/plain-file staging and journaled directory activation.
`InstallStore` exposes installed-package listing, lookup, removal and recovery.
The caller supplies an explicit private root, a Tokio runtime, limits and a
cancellation token. No core API chooses a global configuration or prints output.

Use dependency-free recipes without hooks, persistence, environment, shortcuts,
modules or installers. Native EXE/COM `bin` entries support aliases and fixed
arguments. Required unsupported behavior,
cookies, installation notes and unknown execution extensions fail before transfer.
`install_loaded` consumes captured manifests without rereading changed recipe files.

Install failures identify the requested operand and list the actual unsupported
manifest fields, such as `bat: unsupported features: pre_install, persist, env_set`.
Each failure is reported once and the command exits unsuccessfully. The resolved
manifest path is retained in CLI debug diagnostics. These messages do not enable
the missing lifecycle, persistence or environment operations.

The root supplied to `InstallStore` contains:

```text
private-root/
  .dokan-root
  apps/portable/
    generations/txn-<nonce>/
      payload/
      manifest.json
      install.json
      shims/launcher.exe
      shims/<command>.shim
    current -> generations/txn-<nonce>/payload
  shims/
    <command>.exe
    <command>.shim
  .dokan/
    lock
    journal.json
    transactions/
    work/
    cache/artifacts/
```

The selected parent may already contain buckets or unrelated files. Installation
claims only its marker and reserved `apps`, `shims` and `.dokan` namespaces.
Without a recognized marker these directories must be absent or empty. Existing
nonempty installation directories and reparse points are refused except for the
verified `current` junction after initialization. Versions
remain opaque metadata and never become path components. Schema-2 records capture
name/version/architecture, source path, generation, captured-manifest SHA-256,
explicit unverified reasons and shim ownership fingerprints. A journal coordinates
generation publication, the current link and command publication/removal. Upgrades,
reset and migrations remain pending. Marker text identifies ownership, independently
of record schema versions. Clear incompatible development installation data
manually when formats or layouts change. Migrations remain deferred until release.

Build both executables and keep `dokan.exe` and `dokan-shim.exe` together:

```powershell
cargo build --workspace --release --locked
```

The CLI finds the launcher beside itself. Core callers supply its absolute path
through `InstallOptions::shim_launcher`. The launcher depends on Serde/JSON and
narrow Windows bindings, without Clap, Tokio, Git or the package engine. Existing
`junction` support is now a Windows runtime dependency for current links.

One launcher copy per generation backs the command EXEs through hard links.
Adjacent JSON sidecars hold absolute targets and fixed argument text. Launches
preserve caller arguments, working directory, environment, console streams and
exit codes. `$dir` and `$original_dir` use Scoop's literal substitutions. Targets
must be inside the owned payload. Script wrappers, external targets and
`$persist_dir` substitutions are rejected. This is a native subset of Scoop's
behavior, not compatibility with Scoop's on-disk `.shim` format.

Conflicting command names fail before downloads and are checked again under the
activation lock. Uninstall verifies ownership before removing commands. The CLI
prints the shim directory to add to PATH. It does not yet persist PATH changes.

Missing artifacts download concurrently. Every outcome settles before successful
independent packages stage and activate. A failed artifact blocks its own package.
Successful downloads remain cacheable even if another artifact blocks that package.
Cache bypass avoids constructing ArtifactCache. Verification skip remains explicit
in installed records. Blocking preparation/cache/staging/state phases run on
bounded, awaited blocking workers.

Journal intent precedes activation/removal. Recovery reconciles matching intent
under the short activation lease. Tests cover abrupt exits at each recorded
boundary, partial deletion, locked Windows files, corruption and junctions.
Power-loss durability and orphan preparation/work cleanup remain pending.

The portable executor reuses existing core dependencies. The CLI uses Tokio for its installation
runtime and Ctrl-C cancellation. Other supported commands run synchronously.
See [RUST_REVIEW.md](RUST_REVIEW.md) for review evidence.

## Subprocess foundation

The core `run_process` API supervises explicitly configured Windows executables
using Tokio and process-wrap. It preserves OS-native arguments, uses a supplied
environment and working directory, closes stdin and drains both output streams
with byte budgets and bounded tails. Cancellation/timeouts terminate the job,
and structured errors retain output plus secondary cleanup failures. This is
the foundation for the [PowerShell design](docs/powershell.md).
The `run_powershell` adapter launches a caller-selected powershell.exe/pwsh.exe
with `-NoLogo -NoProfile -NonInteractive -File` for an explicit local .ps1 file.

`PowerShellSession` provides an explicit core hook adapter on Windows. One process
serves one package operation through an authenticated local named pipe. The caller
supplies context, configuration, environment, paths and limits. All six Scoop hook
phases, script-only installers, message/path helpers and effective manifest
snapshots are tested against pinned Scoop functions on PATH-discovered PowerShell
engines. `take_events` exposes bounded typed helper messages and PowerShell error
records for Rust callers. Terminal errors retain their structured record even
when the display queue is full. Raw console streams remain final byte captures.
PowerShell owns helper text, colors and information-stream behavior. Structured
events supply Rust diagnostics alongside those console captures. Custom Rust
rendering is deferred until there is an installation lifecycle caller.
This is a tested subset, not full Scoop compatibility. Live raw output events,
native helper dispatch and installation lifecycle integration remain pending.
Portable installation still rejects recipes requiring scripts or integrations
beyond the supported native commands.

## Scoop schema coverage

The source model represents all **31 named root properties** in Scoop schema.json
at commit `e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f`, together with the named fields
in its architecture, installer/uninstaller, license, module, checkver, autoupdate,
and hash-extraction objects. A synthetic fixture and regression tests live in
`crates/dokan-core/tests/fixtures/schema-fields.json` and `tests/schema_fields.rs`.

Source: [Scoop schema.json](https://github.com/ScoopInstaller/Scoop/blob/e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f/schema.json).

This is **field modeling and partial validation**, not complete JSON Schema
conformance or implementation of every field's runtime behavior.

The parser checks typed shapes, required version/license identifiers, selected
nonempty lists, binary/persist tuple lengths, and shortcut lengths. It supports
string/object SourceForge rules, object/list hash extraction, and both `jp` and
`jsonpath` keys. Script text and update templates remain literal. Unknown keys
are retained and reported rather than rejected.

Remaining schema differences include:

- Full URI/context, regex, JSONPath, and version-pattern validation. Selected
  HTTP(S) sources and digest syntax are checked during planning, while inspection
  remains tolerant.
- Hash extraction `mode` and algorithm enum restrictions.
- Array uniqueness and some minimum-length constraints.
- The uninstaller `oneOf` requirement for `file` versus `script`.
- Exact `additionalProperties` rules and properties allowed in each context.
- Arbitrary object values: `cookie` and environment maps currently require strings.
- `null` handling and binary/persist tuple limits differ from the schema.

`LoadedManifest::manifest()` exposes typed source data, including cookies,
`$schema`, and comments. These source-only properties are not repeated in the
inspection report. `LoadedManifest::document()` retains original JSON values,
but not source whitespace or key order. Inputs are limited to 1 MiB.

Inspection JSON uses schema version **2**. Downloads contain URL/hash lists.
`installation` contains effective settings for `default` and each architecture.
Architecture properties inherit root values individually. objects replace whole
properties rather than merging their members. `unknown_fields` contains extension
paths. Normalized reports include license, binaries, persistence, environment and
extraction settings, shortcuts, scripts, suggestions, notes, modules, and update
recipes. Report schema versions describe Dokan output, not the Scoop input format.

## Diagnostic logging

The core emits structured `tracing::debug!` events and `debug_span!` spans for
bucket operations, search/cache decisions, downloads, staging, activation/removal
and recovery. It never initializes a subscriber, reads logging configuration or
prints diagnostics itself. Async operations and installer blocking workers retain
the caller's logging context. Events omit URLs, headers, recipe text and payloads.

The CLI accepts plain levels such as `RUST_LOG=debug` and module-prefix filters,
writes timestamped diagnostics with source labels to stderr and defaults to
disabled diagnostics. Terminal output uses ANSI level colors. Failed installs
include resolved manifest paths only in debug diagnostics. Batch completion logs
say `Installation finished` with success/failure counts, and empty transfer
batches do not announce downloads. File logging is deferred.

Git bucket logs identify cloning/fetching, tree checks, checkout and completion.
Readable progress shows receiving/indexing/delta percentages, counts and byte
sizes such as `18.4 MiB`. Checkout reports completed/total steps. `bytesize`
handles byte formatting without optional features or transitive dependencies.
Callback progress is throttled to once
per second, plus initial and completion reports. These are phase counters, not
an overall percentage or ETA. Connection/server waits do not produce heartbeat
messages when libgit2 has no new progress to report.

## Development storage policy

Storage directories use plain names: `search/`, `artifacts/`, `.dokan/`,
`generations/`, `shims/` and `apps/`. Names are constants in their owning modules.
Format/schema versions stay in the data,
separate from directory names. During development, incompatible development
databases can be discarded and rebuilt instead of migrated. Released-format
migrations will be designed after release.

This path change does not migrate, rename or delete existing directories. Reset
development data manually when needed. Existing installation-state validation
continues to reject unsupported records rather than silently discarding them.

## Development

Project tracking and contributor guidance:

- [TODO.md](TODO.md): implemented behavior, missing work, and command status.
- [PLAN.md](PLAN.md): ordered phases, dependencies, and acceptance criteria.
- [ARCHITECTURE.md](ARCHITECTURE.md): current modules and intended engine pipeline.
- [PowerShell architecture](docs/powershell.md): planned subprocess, compatibility and recovery boundaries.
- [CONTRIBUTING.md](CONTRIBUTING.md): development workflow and verification baseline.
- [AGENTS.md](AGENTS.md): repository instructions for coding agents.

```powershell
cargo test --workspace --locked --offline
cargo fmt --all --check
cargo clippy -p dokan-core --all-targets --locked --offline -- -D warnings
```
