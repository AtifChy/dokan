# Implementation plan

This plan orders work. [TODO.md](TODO.md) owns completion status. The baseline is
the initial scaffold at `51f44f8`. current completion is tracked in TODO.md.
No deadlines or performance claims are implied.

## Direction

Build a Windows package manager with a reusable Rust engine and familiar Scoop
commands/flags. Existing field models are inputs to future engine operations.
They do not establish installation support. Preserve current user choices:

- Focus on the core before implementing the remaining command handlers.
- Keep Clap responsible for parsing, help, and future completions.
- Keep planning internal. there is no user-facing plan command.
- Support Scoop syntax/behavior deliberately without emulating PowerShell CLI quirks.
- Defer clap_complete until shell completion work.
- Keep development storage directories unversioned. Reset/rebuild development
  databases as needed and design migrations after release.
- Measure performance. bound work and memory rather than adding concurrency everywhere.

See [ARCHITECTURE.md](ARCHITECTURE.md) for current and intended boundaries.

## Phase 0: Make compatibility expectations testable

Tasks: pin schema and command reference data. document tolerant versus strict
validation. cover missing command registration, config syntax, and overstated
help. remove unused-error warnings. verify the minimum Rust toolchain in CI.

Dependencies: existing Cargo/Clap/Serde/thiserror only. A strict JSON Schema
validator is a separate choice, not a prerequisite for preserving unknown data.

Acceptance: automated tests identify missing upstream names/flags and known
schema deviations. help truthfully describes implemented behavior. current
tests/formatting/core lint remain green and workspace strict lint becomes green.
This phase can proceed alongside the first core source APIs.

## Phase 1: Configuration, paths, and local sources

Local lookup and core persistent bucket registration are implemented. BucketStore
accepts an explicit root, registers external local sources and owns git2 clones
with fast-forward refresh/removal, revision records, writer leases and atomic
registry replacement. New HTTPS clones are depth 1, with incremental refresh
retaining connecting history. Local clones remain full-depth. Live TLS/proxy
compatibility and representative clone benchmarks remain pending.
Batch refresh uses bounded blocking workers under one writer lease and serialized
registry metadata saves after in-place git2 updates. All CLI refresh paths use four workers and index successful
sources sequentially afterward. Ordered results, unavailable sources and joined
cancellation preserve package lookup and publication boundaries. The concurrency
default remains unmeasured.
Core metadata search now supports modern/legacy/nested
layouts and a rebuildable redb/postcard cache. A shared reader bounds actual
source reads across indexing/fallback, while Git diffs and file stamps select
changed rows. Metadata and revision publish in one transaction. Incompatible
indexes rebuild as schema 3. After a successful clean managed refresh, unchanged
error-free Git revisions skip index inventory and row validation. Search does not
validate installation recipes.
CLI bucket/search/info/cat wiring and root precedence are implemented and tested.
Apply future CLI additions directly with their relevant core integrations. Unpublished bucket
clones and registry temporary files now use `temp/buckets`, with cooperative
add cancellation and writer-locked orphan cleanup. The root uses apps, buckets,
shims, persist, state, cache and temp, with search indexes under cache/search.
Bucket add/removal use registry-committed journals
with process-crash rollback and retryable cleanup. Cache quota/quarantine cleanup, installation/global configuration and
additional source forms remain pending. Complete one callable operation before
expanding policy controls. Public artifact APIs verify independently. The internal
installer carries owned verified files through cache publication and staging to
avoid repeated digest passes and same-filesystem cache copies.

Tasks: define a dokan-owned root and configuration precedence. resolve explicit
local files and bucket/package identities. register/read local buckets. define
lookup priority, supported layouts, and source errors. Do not scan buckets on
every lookup when direct lookup or an operation-local index is sufficient.

Dependencies: start with std filesystem/path facilities and existing Serde.
Evaluate persistent configuration/catalog formats against actual operations.
do not introduce a database just to read one local manifest.

Acceptance: callers can load a package from temporary test buckets, resolve
explicit sources consistently, and get contextual errors without network access
or global process configuration. Tests cover path traversal, case policy,
duplicate names, malformed recipes, and missing/inaccessible sources.

## Phase 2: Dependency resolution and internal planning

Explicit local dependency graphs and architecture-specific download/extraction
previews are implemented. Dependency-aware installation now binds explicit
requests to install/reuse/failed/blocked actions, checks execution capabilities,
and reconciles installed source identities and architecture. Update reconciliation
now checks complete closures, retains unchanged edges and allows disjoint
architectures in update-all. Hold reconciliation and broader source policies
remain pending.

Tasks: resolve explicit dependencies, deduplicate shared packages, detect cycles
and source conflicts, select architecture, pair URLs/hashes, and preserve
extraction slots. Add installed-state reconciliation when state exists.
Represent unsupported required behavior rather than silently skipping it.

Dependencies: std collections plus existing manifest types initially. Avoid
whole-report serialization/cloning and recursive traversal of unbounded input.
No async runtime is needed for graph construction.

Acceptance: a diamond graph yields each package once in stable dependency-first
order. cycles include the chain. invalid sources/counts/architectures fail before
mutation. all work has explicit limits. Plans preserve source identities and
can be checked again before activation. They remain partial until execution and
required integration capabilities exist.

## Phase 3: Streaming download, integrity, and cache

Expected digest parsing uses `hex`. HTTP(S) source/filename resolution uses `url`
and `percent-encoding`. ASCII names and per-package collision checks are
implemented. Verification policy now distinguishes required checks from missing,
nightly, and explicitly skipped hashes, including dependency plans. Streaming
verification now uses RustCrypto with a chunk API and bounded blocking-reader
helper. A bounded native HTTP(S) batch downloader now writes unique temporary
files, handles redirects/cancellation/timeouts, verifies streams, and returns
per-artifact outcomes without cancelling independent work. Checked-only cache
publication/reuse and bounded orphan-partial recovery are now core APIs. Portable
installation calls these APIs through the CLI. A standalone download command,
Unicode filenames and broader source adapters remain
pending compatibility work.

Remaining tasks: request-input/CLI wiring, bounded retry/resume policy, total
cache quota/age policy, standalone download/staging orphan policy and unverified freshness.
Portable installation now reclaims claimed orphan download/staging workspaces
after journal recovery while independent leases protect live work.
Core use/refresh/bypass modes exist. CLI no-cache maps to bypass.
Future update/download force policy remains pending.
The cache refuses unverified reuse and never replaces a corrupt entry implicitly. Filenames are already resolved before extraction planning.

The core now uses bounded concurrent downloads with one shared client and hashes
each native transfer as it streams, then compares at completion. The executor
finishes the download phase before installation, collects per-artifact failures,
and installs only the
dependency closures of ready requested roots in stable dependency-first order.
An artifact failure blocks its package and dependents, while independent work
continues. Explicit cancellation stops the whole operation. Preserve completed
cache entries and report partial success honestly. installation is not globally
atomic. The native downloader uses two to five concurrent ranges for eligible
artifacts larger than 10 MiB. Measure time to a verified file on Windows before
changing that policy or deciding whether to offer an optional aria2 backend.

Digest implementations use RustCrypto. Transfers use Reqwest with native TLS,
HTTP/2 and system-proxy features, Tokio for I/O/timeouts, futures-util for bounded
completion polling, tokio-util for cancellation, and tempfile for owned files.
Axum is used only for loopback fixtures. Measure Windows TLS/proxy behavior and
build/runtime footprint. controlled HTTPS/proxy/HTTP2 tests remain follow-up work.
Cache identity uses existing digest/hex types. same-directory publication uses
tempfile and Rust standard file leases. No new cache runtime dependency is needed.
Retries/resume and broader failure recovery remain pending. Keep backpressure and
avoid reading complete artifacts into RAM.

Acceptance: a local test server exercises valid downloads, redirects, truncation,
timeouts, corruption, and cancellation. Failed verification never publishes a
trusted cache entry. Tests do not require live upstream services.

## Phase 4: Supported portable archive staging

Implemented: classic ZIP Stored/Deflate and plain-file staging, archive-indexed
extract_dir/extract_to, Windows-safe ASCII paths, collision/resource checks,
current-plan revalidation, cancellation and owned temporary cleanup. The combined
loopback regression covers download, cache publication, offline reuse and ZIP
staging. The portable executor now connects this output to journaled activation.

Remaining: ZIP64/Unicode/broader archive helpers, standalone staging ownership and
additional executor integrations. Portable activation/state are implemented for
the first supported recipe slice. Do not delay integration work for every archive backend.

Dependencies: zip 9 with only its Rust Deflate backend. tempfile for owned stage
directories. Windows-only junction supports current links and reparse-point
tests, with its admin feature disabled. Callers bound blocking workers. No
database or shell execution is necessary to unpack the supported ZIP slice.

Acceptance: fixtures cover wrapper folders, multiple archives/plain downloads,
unsafe paths/links, case collisions, corrupt archives, and oversized expansion.
Staging never escapes its owned root or alters the active installation on failure.

## Phase 5: First durable installation and removal

Implemented: explicit validated installation layout, bounded schema-3 records,
one validated installed recipe and fingerprint, stable generations, verified current links,
journaled activation/removal, short writer leases and process-interruption
recovery. Core callers install local or captured
recipes and use installed listing/lookup/removal through `InstallStore`.
CLI and core now share the selected bucket/install root, with packages under
`apps/<name>` and commands under `shims`. Initialization claims only empty or
already owned installation namespaces. Incompatible development installation
data can be cleared manually. Migration handling remains deferred until release.
Portable CLI commands now call those APIs. Required unsupported behavior fails
before transfer. Explicit dependency execution and uninstall protection are now
implemented through the active CLI. Named/all package updates now use fresh source
availability, bounded native version ordering, complete closure downloads and a
separate replacement journal. Old/new sessions use the update operation, with
program-file rollback copies only for removal hooks, persistent-data preservation,
one previous generation and separately retryable retirement. Reset, historical
selection, cleanup commands and self-update remain pending. Per-user package holds
are persisted in installed records and excluded from named/all/forced updates.
Claimed orphan preparations and operation workspaces now recover after process
termination.
Power-loss durability remains deferred.
Use the real portable caller to refine artifact
ownership and avoid redundant preparation, without weakening independent API
verification contracts.

Tasks: define installed state, journaled activation, current-version links, root
locking, uninstall, and interruption recovery. Start with a supported portable
recipe and explicit capability limits, then add upgrade/reset/cleanup behavior.

Dependencies to evaluate: atomic-file/state storage and Windows link/filesystem
APIs. Choose state persistence based on transaction/recovery needs. A cache/index
may be rebuilt. authoritative installed state and journals must survive failures.

Acceptance: isolated-root integration tests install and remove a supported
package. termination at each mutation boundary can be reconciled. Transfer and
extraction happen outside a short activation lock. Unsupported required hooks
or integration actions fail before activation.

## Phase 6: Package integration and PowerShell compatibility

Direction selected: [PowerShell subprocess architecture](docs/powershell.md).
Use one lazy session per package operation with Tokio and process-wrap. Keep
Rust responsible for integration, installed state and journal decisions. The
bridge provides a documented subset of Scoop variables, helpers and hook scope.

The shared bounded subprocess foundation is implemented in `process/mod.rs` and
`process/windows.rs`. It accepts explicit commands and environment, supervises
Windows jobs and retains bounded diagnostic tails. `powershell/mod.rs` retains
the explicit file adapter. Its session adapter now implements a private local
control pipe, engine handshake, persistent operation context, all six hook phases,
basic helpers and validated effective-manifest snapshots. Offline differential
tests use pinned Scoop functions and both available PowerShell engines. A bounded
event receiver exposes helper levels/text and structured ErrorRecord metadata.
Terminal failures retain that metadata even if display events are dropped.
PowerShell owns helper console formatting and stream behavior. Typed events
supply Rust diagnostic metadata. Custom Rust rendering is deferred until an
installation lifecycle caller exists.
All six script phases, persistence, user env_set, owned recipe PATH entries,
shortcuts, modules and expanded notes are connected to installation and removal.
The CLI supplies per-user destinations and explicit PowerShell engine selection.
Native installer files, script/external shims and managed external-command helpers
are connected. Live raw events and journaled mutating helper dispatch remain pending.

Implement in reviewable slices:

1. Bounded process runner, explicit engine options, output handling and awaited cleanup.
2. Dedicated control pipe, engine handshake, whole-block execution and basic helpers.
3. Stable generations, current links, the operation lease and pre-install phase
   recovery are implemented. All script phases now use explicit recovery boundaries.
4. Native EXE/COM shims and owned aliases/arguments are implemented in a separate
   launcher crate. Persistence, user env_set, PATH entries, shortcuts and modules
   are implemented with ownership-aware removal. Continue with helper dispatch
   and retained bucket execution assets.
5. Script-only installer/uninstaller and post-install/removal hooks are connected.
   Continue with native installer files, helper dispatch and broader integration fixtures.

Process-wrap now uses only its Tokio/Windows wrappers, with the windows bindings
for creation flags, pipe ACLs and snapshot handle checks. Tokio process/net/sync
support is enabled. getrandom supplies independent pipe names and session nonces.
JSON, temporary storage, tracing and error handling reuse existing dependencies.
Keep platform-specific pipe setup narrow.
`dokan-shim` is a separate launcher binary with a small shared sidecar library.
The core uses that library and owns command preparation/publication/removal.
The CLI locates the helper beside itself and renders the PATH hint. Build the
workspace and distribute both EXEs. Windows-only winreg now handles registry values.
The existing junction crate now runs in production for verified current links.
Keep script supervision asynchronous and extraction/filesystem work on bounded
blocking workers. The core does not select a runtime implicitly.

Acceptance: integration ownership is reversible for supported native operations.
persistent data survives updates. command arguments remain exact. controlled
hook tests demonstrate ordering, exit propagation, and documented recovery limits.
All six script phases now run around native integrations using stable paths,
validated mutations and explicit interruption handling. Post-install failure undoes
owned native effects, early uninstall failure keeps the installation and failed
post-uninstall preserves saved data. Do not automatically replay hooks after a
crash or claim completion before native commit and successful worker teardown.

## Phase 7: Complete Scoop-compatible command execution

Wire core APIs into install/download/depends/info/list and then the remaining
commands in [TODO.md](TODO.md). Add Git bucket synchronization, search,
cache management, import/export, aliases, diagnostics, and the remaining remote
integrations. Add shell completions using the existing Clap tree when requested
for that stage. Do not create a parallel command metadata/parser implementation.

Dependencies to evaluate: Git integration, a rebuildable search catalog if
needed, and clap_complete for completions. Keep each addition owned by the crate
that uses it. shared versions can remain in workspace.dependencies.

Acceptance: each implemented command has behavior/exit/output tests, retains
the promised upstream options, and does not silently accept unfinished actions.
Subcommand presence alone is not completion.

## Phase 8: Maintainer features and release readiness

Implement release discovery/checkver/autoupdate evaluation after the package
core works. Add failure injection, performance baselines, documentation,
packaging, checksum/signing strategy, and supported-target CI. Resolve ownership
and third-party licensing before release. Publication is a separate explicit action.

Acceptance: the supported feature matrix matches real behavior. release artifacts
are reproducible/verifiable within the chosen process. startup, memory, and
throughput claims have measurements on representative Windows systems.

## Decisions to settle as the corresponding phase begins

| Decision | Timing | Required evidence |
| --- | --- | --- |
| Strict schema validation versus tolerant runtime reading | Phase 0 | Pinned schema, actual recipes, existing extension policy |
| Root layout and configuration/global-install precedence | Phase 1 | Windows usability and ownership/recovery requirements |
| Architecture detection and emulation fallback | Phase 2 | Windows versions, supported targets, explicit request semantics |
| HTTP/TLS/runtime/digest backends | Phase 3 | Platform behavior, dependency footprint, streaming tests |
| State storage and catalog backend | Phases 1/5/7 | Access patterns, durability, migrations, rebuildability |
| Archive/helper coverage and limits | Phase 4 | Representative packages and failure cases |
| PowerShell/Scoop compatibility contract | Phase 6 | Real required helpers/hooks and recovery limitations |

These are implementation decisions to resolve with evidence, not automatic
requirements to pause for permission. Follow the user's current instructions.

Batch uninstall now shares dependency admission under one operation lease, uses
dependents-first execution and rebuilds metadata after hooks or uncertain failures.
Core callers receive per-request outcomes in argument order. CLI uninstall uses
the batch API, and single-package APIs remain available.
