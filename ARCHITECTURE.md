# Architecture

## Current implementation

```mermaid
flowchart LR
    Args[Command-line arguments] --> CLI[dokan-cli: Clap]
    CLI --> Buckets[Bucket and discovery handlers]
    Buckets --> Request
    CLI --> Portable[Portable command handlers]
    Portable --> Executor
    CLI --> Loader[dokan-core: LoadedManifest]
    File[Local JSON file] --> Loader
    Loader --> Source[Typed Manifest and original JSON values]
    Source --> Report[ManifestInfo schema 2]
    Report --> Output[CLI text or JSON output]
    Request[Core API: package requests and registered buckets] --> Repository[LocalRepository]
    Repository --> Loader
    Repository --> Graph[ResolvedGraph: dependencies first]
    Graph --> Plan[Borrowed architecture-specific previews]
    Plan --> Transfer[Bounded HTTP transfers]
    Transfer --> Cache[Checked artifact cache]
    Cache --> Staging[Private ZIP/plain-file staging]
    CoreCaller[Explicit core caller] --> Executor[Portable installation executor]
    Repository --> Executor
    Executor --> Transfer
    Executor --> Staging
    Staging --> Activation[Journaled generations, current links and installed records]
    Activation --> Shims[Owned native command publication]
    Shims --> Launcher[dokan-shim: standalone launcher]
```

The workspace contains four crates. `dokan-core` provides local bucket lookup,
explicit dependency resolution, partial installation previews, and bounded native
HTTP(S) batch transfers into disposable temporary files. Transfer callers provide
a Tokio runtime. the core does not initialize one implicitly. Explicit blocking
APIs also provide checked artifact caching and private ZIP/plain-file staging.
The search database is rebuildable metadata. Portable installed records and
activation journals are authoritative state. Owned native EXE/COM command
integration, all six script phases, persistence, user env_set, owned recipe PATH entries,
shortcuts and module junctions are implemented in the core. Cookie mapping and expanded
notes also run through the executor; notes return as bounded result data rather than
being mixed into captured script output. Shortcut/module destinations are explicit caller
inputs. The CLI selects per-user destinations without creating unused folders. Native installer files and mutating
helpers remain pending. `dokan-shim` contains a shared binary sidecar format and
an independent launcher binary. The core depends on its library. The launcher
does not link the core, Clap, Tokio or Git. `dokan-cli` locates the built launcher
beside itself, so release builds and distribution include both executables.
The separate `run_process` core API supervises explicit Windows commands through
Tokio/process-wrap, with closed stdin, caller-supplied environment, bounded output
tails, cancellation/timeouts and Job Object cleanup. It is the shared foundation
for PowerShell and future native installer callers. Lifecycle scheduling belongs
to the install module.
`run_powershell` now uses that runner to launch a caller-selected engine with
`-NoLogo -NoProfile -NonInteractive -File` and a caller-owned script path.
`PowerShellSession` adds explicit Scoop context, a private local control pipe,
persistent hook phases and validated effective snapshots. The installer connects pre-install, persistence and user environment values.
All six hook phases are connected. Native installer files and helper dispatch remain pending.
Typed helper-message/error events use a bounded receiver with drop and byte
counters. Terminal failures carry their own ErrorRecord projection. Console
streams remain raw bounded captures, rather than parsed control data.
PowerShell owns helper prefixes, colors and stream behavior. Rust events supply
diagnostic metadata alongside bounded raw console captures. Custom Rust rendering
is deferred until the installation lifecycle has a caller.
`dokan-terminal` owns the CLI's terminal presentation: progress rows, download and
bucket event adapters, captured-output wrapping, summaries and coordinated tracing
writes. It depends on `dokan-core` for typed operation events and has no dependency
on CLI command definitions. `dokan-cli` retains command orchestration, argument
handling, source selection, exit status and logging subscriber configuration.

`dokan-cli` runs local/bucket manifest info, bucket management, cached search,
information, read-only package/custom shim listing/details, owned custom
EXE/COM/BAT/CMD/PowerShell alias add/removal and journaled package-provider
selection for shared aliases, portable
install/list/prefix/status/removal/update/hold/unhold, generation cleanup and
download-cache show/removal. Named/all updates refresh managed buckets and maintain
indexes before explicit core execution. Bare update refreshes managed buckets and
lists available updates without executing package operations. Status fetches
managed bucket refs to inspect upstream revisions without checking out changes or
maintaining search indexes. `status --local` skips remote bucket checks.
Other declared operations fail explicitly. CLI handlers select roots and render
output, while core APIs receive explicit roots and recipes.
CLI feature work is applied directly in `dokan-cli` with focused runtime tests.

CLI text output and typed error Display implementations use `dunce::simplified`
only when formatting paths. Filesystem operations, installed records and JSON
source paths keep the original canonical values. Required extended-length,
device and UNC syntax is preserved. The dependency has no transitive packages or
build script and performs no I/O for display simplification.

The core `BucketStore` takes an explicit root and stores an ordered schema-1
registry in `state/buckets.json`, with managed checkouts in `buckets/<name>`. Native
git2/libgit2 handles public HTTPS/local cloning and fast-forward-only refresh.
New HTTPS clones request depth 1. Local clones remain full-depth because that
transport rejects shallow fetch requests. Refresh retains the shallow boundary
and connecting commits, using the existing history checks rather than forcing
each fetch back to depth 1. This does not convert existing full-history buckets.
Writer leases serialize mutations. Registry replacement commits a journaled
checkout transaction. Pre-commit failures restore the old state, and committed
transactions finish cleanup. External local buckets are
registered by reference and their source files are preserved on removal. Git
tree/transfer budgets and dirty/history checks protect managed operations.
`update_many_observed` holds one writer lease while bounded scoped threads fetch
and fast-forward active repositories in place. git2 handles object integrity,
checkout changes and tracked-file deletion. No refresh copies, fingerprints or
checkout publication journals are created. Repository-state checks and the
pre-fetch upstream read precede transfer, and the working-tree clean scan follows
it, so buckets in one batch reach the network together instead of queueing behind
each other's scans. The coordinator saves HEAD metadata
serially, restoring its in-memory registry entry on save failure without undoing
Git changes. A later clean refresh repairs stale metadata. Results retain input
order and independent failures. Cancellation stops dispatch and joins active
workers. Once checkout starts, branch advancement and the registry-save attempt
finish before returning. Checkout errors or abrupt exit can leave partial changes
and dirty state, which is reported without automatic reset.
One CLI source-refresh routine uses four workers for bare/package update and bucket
update, then reconciles available indexes sequentially, including local indexes in
all-source selections. A successful clean Git refresh can reuse an error-free index
at the same revision without walking manifest inventory or cache rows. Missing,
changed, malformed and local indexes use ordinary reconciliation. Optional typed
cache observations bracket actual reconciliation and distinguish its publication
result from fallback scans. Warm checks are silent,
so the separate indexing phase appears only for real work. Failed Git sources retain their ordered unavailable
entries for package resolution. Waiting index rows do not tick. Core concurrency
is caller-selected and independent of per-bucket budgets, with no performance
claim. Transfer and fetched-tree metadata budgets remain enforced. Refresh relies
on Git for content integrity, without whole-workspace content verification.
Workspace budgets remain relevant to add/remove transactions and recovery.
The separate bucket-status API serializes fetch-only remote checks under the
bucket lease, reports whether upstream has commits beyond HEAD, and leaves the
checkout, registry revision and search index unchanged.
Unpublished clone and registry temporary files live under `temp/buckets` on the
same filesystem as their destinations. Bucket add accepts an explicit cancellation
token. The CLI registers Ctrl+C before starting the blocking worker and awaits
its cleanup. Transfer/checkout callbacks and tree traversal observe cancellation.
After checkout publication begins, the bounded registry commit completes.
Installation metadata publication uses `temp/install`, and both installation
leases protect abandoned metadata cleanup. Recoverable bucket work stays
in `state/bucket-transactions`, separate from disposable clone cleanup.
Writer-locked recovery removes exact owned temporary names with bounded traversal,
rejecting links and preserving unrelated work. Read-only calls never recover.
Schema-1 bucket journals retain before/after registrations, ordering, candidate
identities and checkout fingerprints. Recovery compares the registry against the
recorded states to determine whether publication committed, then resumes rollback
or cleanup without network access. Both paths tolerate repeated process exits.
Foreign changes fail closed. Locked committed cleanup warns and prevents another
mutation of that bucket while unrelated mutations and reads remain usable.
`BucketStore::recover` is explicit, and mutations recover under the writer lease.
Bucket reads report unfinished publication without changing storage. Core metadata search and redb/postcard cache
reconciliation are separate from bucket mutation. The CLI explicitly
maintains the derived index after mutations, preserves independent refresh
successes and keeps output failures distinct.

| File/module | Responsibility |
| --- | --- |
| `crates/dokan-core/src/manifest/mod.rs` | Bounded loading, root/architecture model, partial validation, normalized reports |
| `crates/dokan-core/src/manifest/remote.rs` | Explicit HTTP(S) manifest fetch for download operations, with size/time limits and validated bounded redirects |
| `crates/dokan-core/src/manifest/fields.rs` | Scalar/list entries, licenses, installers, shortcuts, modules, extensions |
| `crates/dokan-core/src/manifest/updates.rs` | Checkver/autoupdate/hash-source recipe data |
| `crates/dokan-core/src/package.rs` | Validated requests and canonical bucket/package identities |
| `crates/dokan-core/src/repository.rs` | Explicit local buckets, source lookup, owned loaded/resolved packages |
| `crates/dokan-core/src/buckets/mod.rs` | Explicit persistent registrations, bucket lifecycle/history lookup, records, limits and structured errors |
| `crates/dokan-core/src/buckets/git.rs` | Native Git source policy, clone/fast-forward, history checks and tree/transfer budgets |
| `crates/dokan-core/src/buckets/storage.rs` | Bounded schema-1 registry, checked storage paths, writer leases and atomic replacement |
| `crates/dokan-core/src/layout.rs` | Shared top-level names for apps, buckets, shims, persist, state, cache and temp |
| `crates/dokan-core/src/buckets/work.rs` | Private same-filesystem temporary storage and bounded recovery of unpublished clone/registry work |
| `crates/dokan-core/src/buckets/transaction.rs` | Add/remove checkout fingerprints, registry commit decisions and resumable bucket rollback/cleanup |
| `crates/dokan-core/src/catalog/mod.rs` | Bounded nested discovery, path selection, query compilation and direct metadata search |
| `crates/dokan-core/src/catalog/metadata.rs` | Borrowed JSON projection, shared source-read budget, owned cache fields and common result matching |
| `crates/dokan-core/src/catalog/persistent.rs` | redb transactions, shared row decoding, Git/local reconciliation, recovery/fallback and cache cleanup |
| `crates/dokan-core/src/resolve.rs` | Bounded iterative dependency traversal, cycles/conflicts, source-aware previews |
| `crates/dokan-core/src/plan.rs` | Original URLs, parsed sources/digests, filename conflicts, extraction settings, capabilities |
| `crates/dokan-core/src/digest.rs` | Algorithm-specific expected digest arrays, hex decoding, canonical display/serialization |
| `crates/dokan-core/src/verification.rs` | Verification requirements, operation policy, and explicit bypass reasons |
| `crates/dokan-core/src/stream_verification.rs` | Incremental digest comparison, completed outcomes, byte caps, bounded reader verification |
| `crates/dokan-core/src/download/mod.rs` | Transfer options, native HTTP client, request/result ownership and typed errors |
| `crates/dokan-core/src/download/scheduler.rs` | Bounded fair host eligibility, per-artifact outcomes, ordered results, redirect rescheduling |
| `crates/dokan-core/src/download/progress.rs` | Optional borrowed transfer events, throttled accepted-byte snapshots and short failure phrases |
| `crates/dokan-core/src/download/transfer.rs` | HTTP validation, header/redirect policy, stream hashing/writes, byte budgets, close/cleanup |
| `crates/dokan-core/src/cache/` | Checked-only immutable blobs, revalidated readers, no-overwrite publication, root leases and bounded partial recovery |
| `crates/dokan-core/src/staging/` | Bounded classic ZIP/plain-file staging, envelope guard and Windows-safe output paths |
| `crates/dokan-core/src/install/current.rs` | Verified current-link publication and removal |
| `crates/dokan-core/src/install/shims.rs` | Effective native commands, ownership checks and journal-driven publication/removal |
| `crates/dokan-shim/` | Shared binary sidecar format and independent Windows launcher |
| `crates/dokan-core/src/download_source.rs` | HTTP(S) URL parsing, rename fragments, percent-decoded local basenames, Windows name policy |
| `crates/dokan-core/src/error.rs` | Typed loading, validation, source, graph, and planning errors |
| `crates/dokan-core/src/process/mod.rs` | Explicit subprocess requests/limits, captured stream tails and structured failures |
| `crates/dokan-core/src/process/windows.rs` | Tokio/process-wrap Windows jobs, concurrent pipe reads, timeout/cancellation and cleanup |
| `crates/dokan-core/src/install/progress.rs` | Optional typed phase boundaries and per-package fetch/install outcome callbacks |
| `crates/dokan-core/src/install/lifecycle.rs` | Ordered install/removal script phases, effective validation, saved context and awaited teardown |
| `crates/dokan-core/src/install/persist.rs` | Owned persistence mappings, link validation and unlinking |
| `crates/dokan-core/src/install/environment.rs` | Explicit user registry values and conditional ownership undo |
| `crates/dokan-core/src/install/integrations/mod.rs` | Explicit shortcut/module destinations, prepared bytes and junction ownership, PATH-list inputs and conditional cleanup |
| `crates/dokan-core/src/install/integrations/windows.rs` | Thread-local COM boundary for native Unicode shell links |
| `crates/dokan-core/src/install/cookies.rs` | Validated sensitive cookie headers without a persistent cookie jar |
| `crates/dokan-core/src/powershell/mod.rs` | Explicit PowerShell .ps1 invocation and hook session exports |
| `crates/dokan-core/src/powershell/session.rs` | Persistent operation context, phase requests, snapshots and awaited cleanup |
| `crates/dokan-core/src/powershell/events.rs` | Typed hook phases, helper levels, ErrorRecord projections and event counters |
| `crates/dokan-core/src/powershell/protocol.rs` | Bounded typed control frames |
| `crates/dokan-core/src/powershell/pipe.rs` | Local named-pipe ACL and Windows security boundary |
| `crates/dokan-core/src/powershell/bridge.ps1` | Worker context, phase execution and snapshot transport |
| `crates/dokan-core/src/powershell/compat.ps1` | Tested Scoop hook invocation and basic helper subset |
| `crates/dokan-cli/src/cli.rs` | Typed argument tree, architecture spelling/aliases, generated help |
| `crates/dokan-cli/src/info.rs` | Borderless manifest-info summary, styling, and wrapping |
| `crates/dokan-cli/src/root.rs` | CLI-only root precedence |
| `crates/dokan-cli/src/commands/bucket.rs` | Bucket lifecycle and derived-index maintenance |
| `crates/dokan-cli/src/commands/cache.rs` | App/version cache listing and shared-blob-safe eviction |
| `crates/dokan-cli/src/commands/cleanup.rs` | Installed generation retirement and optional stale cache reference removal |
| `crates/dokan-cli/src/commands/discover.rs` | Cached search and registered/local recipe info/cat |
| `crates/dokan-cli/src/commands/install.rs` | Portable core callers, runtime/cancellation and output |
| `crates/dokan-terminal/src/progress/` | Shared terminal state, session lifecycle, layout/output coordination and summaries |
| `crates/dokan-terminal/src/progress/live.rs` | Shared named/batch-keyed live rows and append-only result records |
| `crates/dokan-terminal/src/progress/packages.rs` | Download rows and package lifecycle event adapters |
| `crates/dokan-terminal/src/progress/buckets.rs` | Bucket clone rows and phase display |
| `crates/dokan-cli/src/main.rs` | Dispatch and exit handling |
| `crates/dokan-core/src/install/engine.rs` | Owned recipe/artifact orchestration through bounded network and blocking phases |
| `crates/dokan-core/src/install/graph.rs` | Explicit request binding, retained dependencies, bounded graph scheduling and per-request/package outcomes |
| `crates/dokan-core/src/install/state.rs` | InstallStore, validated layout, schema-4 records, package-scoped activation/removal journals and recovery |
| `crates/dokan-core/src/install/work.rs` | Independent workspace leases, versioned ownership claims and bounded orphan cleanup after journal recovery |
| `crates/dokan-core/src/install/fs.rs` | Bounded state reads/tree traversal, containment and filesystem publication |
| `crates/dokan-cli/src/error.rs` | CLI output/core errors and broken-pipe classification |

## Diagnostic boundary

Core operations emit `tracing` events/spans through macros, with no formatting,
environment reads or subscriber initialization. Events summarize operation and
artifact outcomes rather than recording each transport chunk or indexed file.
Additional aggregate scans are gated on the corresponding event's level. No performance gain
is claimed. dokan events omit URLs, headers, recipe bodies and payload contents.

The installer instruments futures and propagates both its subscriber and current
span into bounded blocking workers. Entered-span guards stay in synchronous code.
These diagnostics do not replace structured errors, returned notices or journals.

Operation milestones and their package/bucket spans use INFO so filtering out
DEBUG retains their identity. Internal decisions and throttled Git counters use
DEBUG, and download request dispatch uses TRACE. Interrupted installation
recovery uses WARN, while cleanup failures that cannot be returned use ERROR.
Returned errors and notices remain the caller's responsibility and are not
repeated as warning/error events at each layer.

The CLI owns subscriber configuration and stderr formatting. It uses
tracing-subscriber's `Targets` for global levels and module prefixes, includes the
target and timestamp in output, defaults off and rejects invalid filters. ANSI
level colors are enabled only for terminal stderr.
No logging thread, file rotation or exported telemetry is introduced.

Download progress is a separate optional observer boundary. `Downloader` reports
borrowed batch indices, package/file labels, accepted byte counts, optional declared
lengths and terminal outcomes. It throttles intermediate updates to 100 ms per
artifact and flushes final counts before completion/failure. Completion follows
file flush/close and successful verification. Redirects retain the original input
identity. Failed and Cancelled carry short static report phrases mapped from
typed errors through `progress_reason`, so rows never render paths or transport
detail. The installer forwards the observer and supplies package labels, while
cache hits emit no transfer progress. Callbacks run synchronously and must return
promptly without panicking.

The installer also reports typed Preparing, Fetching and Installing boundaries
through an optional phase observer, plus per-package `Fetched`, `Installing`,
`Installed` and `Failed` events. `Fetched` events announce every surviving package
in batch order before dispatching, including cache-only packages, so a renderer
can pre-create rows and align columns before any bytes flow. Per-package install
events fire around each sequential package inside the installing worker. Display
text remains in the CLI. No progress subscriber is installed in the core.

Package observers also borrow each settled installation/removal result before its
terminal notification and before the next package starts. The CLI uses original
operand context to report errors and forwards bounded process tails and notices
once per package. Existing returned results retain their ownership and do not get
cloned for reporting. Removal uses the same optional observer boundary.

Actual script start/finish frames and bounded script-returned text travel over the
existing PowerShell control pipe and bypass the lossy diagnostic queue. Synchronous
optional observers forward them to package observers. Empty/unselected hooks emit no
status frames. Explicit show_hook_status options in installation/session
configuration default to true, preserving compatibility framing. Interactive
installation opts into output capture; redirected execution keeps ordinary process
output. Native-process output remains package-level rather than being guessed from
its timing relative to control frames.

The terminal crate owns indicatif styles, MultiProgress, a shared named/batch-keyed
live-row store, and its cleanup guard. Read-only commands frame nothing. All supported mutations use one coordinated
display and summary, including uninstall, bucket removal/refresh and bare update.
Install prints the elapsed-time outcome
and the three core phase notifications. Bucket add prints a Connecting to bucket
step from a core event before transport starts, then Cloning bucket on the first
transfer callback and Checking out bucket at checkout. No connection percentage
is inferred. The connection event can cancel before entering the clone call.
Bucket add includes a final search-indexing phase. Local registration skips clone
stages, and refresh/removal rows describe their real cache operations.
The transfer row commits under the clone step when checkout starts, and its own
row commits under the checkout step at completion. Rows are keyed by package name
and commit one line in
batch order with bold names, dim versions and short byte phrases; committed
finished lines never redraw, while active and committed rows share a fixed
two-segment gauge column and right-aligned columns, so size, reason and time
fields use shared marker/gauge/detail/time spacing and a 24-column minimum label
area across command families. Longer labels expand using terminal display width,
including opaque Unicode versions, without truncation. Announcements collect labels without drawing, and the first
transfer formats waiting rows once with the final batch width. Cache-only batches
materialize at the installing boundary. Waiting and cached rows stay static.
Only packages with active transfers tick, pausing between queued artifacts, and
the current sequential install row ticks. Cache-only rows commit at the installing
boundary. Failures retain their cross mark even without a short reason.
Install rows commit live per package as the sequential
installing loop reports. Package operations and refresh/index work use the same
live-row API, with command-specific event adapters. The palette styles through the
console crate (green checks, red cross marks, cyan `::` phase markers, gauges and spinners) and applies colors
only on interactive stderr, honoring NO_COLOR and CLICOLOR detection.
Only interactive stdout and stderr with a supported draw target enable observers.
Redirecting either stream preserves the existing plain transcript and stream destinations.
Diagnostic filtering still
controls only tracing output, and neither the core nor its subscriber controls
progress visibility. Tracing records are buffered and written within the same
MultiProgress suspend lock so redraws do not overwrite diagnostics, including
when progress is hidden. Install and clone rows keep completed handles until a
heading or cleanup detaches the native draw target before release.
The CLI's source refresh adapter maps typed bucket progress into transient rows
keyed by batch index. On completion the display removes the row and appends one
result record, including any failure detail, above the other live rows. This
keeps completed results in scrollback even when some live rows were clipped.
Refresh and update prefix headings with `::` for phases that actually start.
Reporting errors remain retained until authorized work finishes.
The guard clears only unfinished rows. Failure outcomes never print a success
message. Structured CLI outcomes format action/count summaries and named
bucket results with compact elapsed seconds, without repeated package lists or
automatic retry commands.
Captured output is written once under MultiProgress suspension beneath the committed
package row, with vertical prefixes and outcome-dependent styling. Contextual errors
use dim text beneath dim red prefixes. Prior completed rows enter history before
the next package starts. Warnings, errors and mutation confirmations share the same display owner.
Interactive results replace duplicate plain confirmations. A first reporting I/O
error is retained until mutation work settles and follows the existing broken-pipe
and partial-failure policy. It suppresses a successful summary.
There is no progress event queue, global observer or additional async renderer.

Git observers use the existing git2 callbacks and throttle intermediate snapshots
to 100 ms before invoking the renderer, preserving initial states, phase changes
and final counts. Cancellation and resource checks still run on every callback.
Readable diagnostic messages
show the current phase, percentage/counts and IEC byte sizes through bytesize.
Formatting happens only for enabled, throttled events. Each callback
reports its initial state, at most one intermediate update per second, and
completion once. Transfer counters remain distinct from tree checks and checkout
steps. Raw remote progress text and source paths are not logged. Transfer limits
still abort through the same callback regardless of diagnostic configuration.
No overall percentage, ETA or heartbeat during connection/server waits is implied.
bytesize has no enabled optional features or transitive dependencies and requires
Rust 1.85, within the workspace's Rust 1.90 policy.

## Source model and reports

`LoadedManifest` retains both the original JSON values and an owned typed model.
`manifest()` exposes the latter for engine use. `info()` builds a normalized,
owned summary. the executor should not be built by reparsing that summary.

The parser represents the named fields of the pinned Scoop schema, but only
implements some constraints. Unknown fields remain available through extension
maps and original JSON. Cookie/environment maps are currently string-valued.
Schema metadata/comments are source data and need not appear in a summary.

For manifest info, architecture overrides fall back to root values per property.
Objects such as installer and environment maps replace complete properties.
This is not host-architecture detection or package eligibility selection.
Script and template values remain literal. Binary, shortcut, and persistence
positions are normalized after shape checks. JSON report schema 2 uses
`downloads`, `installation`, and `unknown_fields`. it is separate from the Scoop
input schema and is not an executable plan format.

## Intended engine pipeline

```mermaid
flowchart LR
    Request[Package request and configuration] --> Sources[Source lookup]
    Sources --> Graph[Dependency resolution]
    Graph --> Plan[Internal typed operation plan]
    Plan --> Transfer[Download and verify]
    Transfer --> Stage[Private extraction staging]
    Stage --> Activate[Journaled activation and state]
    Activate --> Integrate[Shims, environment, persistence, supported hooks]
```

Local source lookup, explicit dependency resolution, partial planning, native
HTTP(S) transfers, checked caching, ZIP/plain-file staging and journaled activation
exist. Dependency installation reconciles installed source identities and
architecture. Per-user update holds are stored with installed records and honored
by update resolution and generation replacement. Broader integration remains planned.
Ordering follows lifecycle requirements.
In particular, scripts/integration must be represented in the plan rather than
bolted on after activation. Full Scoop hook ordering needs compatibility tests.

Use operation-local source caches and deterministic dependency order. Keep
package identity/source revision separate from display metadata. Plans should
record supported/unsupported actions and the state/source observations they rely
on. Revalidate those observations before changing active state.

Current lookup tries registered buckets in order, or only the explicitly named
bucket. It supports modern `bucket/`, legacy roots and bounded nested discovery.
Flat recipes take precedence. ambiguous nested identities fail. Resolution loads
each identity once per operation, preserves dependency
order, and rejects cycles or conflicting bucket sources for one install name.
Default limits are 1,024 unique packages and 16,384 dependency edges.

`ResolvedGraph` owns manifests. its plans borrow strings and retain bucket IDs
and source paths. Planning takes an explicit architecture, falls back per property
to root fields, and never silently chooses another CPU branch. When checking
ordinary versions, supplied hashes must match URL count. absent hashes remain
explicit. Nightly/skip policies bypass hash interpretation and count checks.
Extraction slots are retained for archive order. filenames are resolved, while
archive classification is deferred.

Each artifact retains its borrowed recipe URL and owns a `DownloadSource` with
a fragment-free parsed request URL and validated basename. URL/percent decoding
uses `url` and `percent-encoding`. names are decoded once and compared by ASCII
case within one package. Source errors retain field/index/package context. The
initial policy permits HTTP(S), excludes embedded URL credentials, and accepts
ASCII basenames of 1–255 bytes. Unicode filename comparison and broader source
support remain pending. No filesystem safety or no-overwrite guarantee is implied
by name validation. staging must enforce those at file creation.

Plan report schema 3 retains structured source data and replaces optional hashes
with verification requirements. The manifest-info report remains schema 2 with
its existing shape. The two reports have independent contracts. URL parsing
adds IDNA/ICU dependencies to the lockfile. it adds no network client or runtime.

Checked artifact hashes are owned `ExpectedDigest` values with fixed-size arrays.
The planner validates effective digest syntax/length after count checks and wraps
`DigestParseError` with field/index context. Hex conversion uses the `hex` crate.
its error remains available in the source chain. Source and manifest-info strings
remain literal, while required expected digests serialize as canonical prefixed hex
strings. Parsing expected bytes remains separate from runtime comparison.

`VerificationPolicy::Check` is the default for `plan()` and graph `plans()`.
The explicit `*_with_policy()` APIs accept `Check` or operation-wide `Skip`.
`ArtifactVerification::Verify` owns the expected digest and describes intent.
it never claims that verification succeeded. `Unverified` records `MissingHash`,
`Nightly`, or `ExplicitSkip`. Skip takes precedence over the other bypass reasons.
nightly matching is exact and ASCII case-insensitive. Each dependency's own
version determines its nightly behavior, so a nightly root does not bypass checks
for stable dependencies. Skip/nightly preserve source and extraction validation.
These APIs add no dependencies, file reads, or CLI execution wiring.

Runtime comparison lives in `stream_verification`. Each `ArtifactVerifier`
borrows a requirement, owns one concrete RustCrypto hasher when checking, and
accepts chunks without buffering the artifact. Callers supply a maximum byte
count. Rejected oversized chunks are not hashed or counted, and the verifier
cannot subsequently finish successfully. `finish()` consumes the state and
returns `VerificationOutcome::Verified` on a match or `Unverified` with its
original reason. Mismatches are structured errors with expected/computed values.
Verified means equality to the recipe digest, not publisher authentication.

`verify_reader()` uses a fixed 64 KiB stack buffer, retries interrupted reads,
and preserves other I/O errors and accepted byte counts. It reads through EOF
from the current position and can consume one byte past the cap to detect excess
input. Callers own file stability, opening paths, and async/blocking scheduling.
Future HTTP callers must establish successful transfer completion and writes
before finalizing. the chunk verifier cannot observe those events itself.
Bypassed checks count bytes but compute no digest or cache fingerprint.

RustCrypto md-5/sha1 0.11.0 and sha2 0.11.1 share Digest 0.11, re-exported
by each backend. Default alloc/OID features are disabled. The lockfile adds 11
packages, including platform-specific entries, with no HTTP/TLS runtime. The
workspace minimum is Rust 1.93 for native extraction dependencies. Earlier locked workspace tests passed on Rust 1.90.0 for
x86_64-pc-windows-msvc. Other target builds and automated CI remain pending.

Required capability markers identify shims, hooks, installers, and other future
integration work. They are not concrete actions or a claim of execution support.
Unknown extensions remain diagnostic data. State observations, source revision
tracking, transport integration, and executable action planning remain pending.

`Downloader` reuses one Reqwest client with native TLS (Schannel on Windows),
HTTP/2 support and explicit system/disabled proxy selection. Redirect following,
automatic retries and decompression are disabled in the client. The engine
follows allowed redirects itself so each destination must reenter its hostname
budget. custom headers are permanently dropped after an origin change. HTTPS
downgrades and embedded credentials are rejected. Response filenames never
override the original planned basename. Full transfers accept 200 responses
without `Content-Range`. Segments require 206 responses identifying the exact
requested interval and total. Both paths require identity encoding.

The default scheduler permits ten active requests globally, with five per hostname.
The per-artifact range count is capped at five independently of these limits.
The scheduler polls at most `max_active_files` workers using `FuturesUnordered`.
Each full or range request consumes one slot and counts against its hostname.
Final verification consumes a worker slot without using the network. Eligible
queued jobs bypass a saturated hostname without reserving a slot while waiting.
Host limits group normalized URL hostnames across
ports/schemes. DNS aliases are separate names. Initial URLs and plans are borrowed.
redirect URLs become owned. The queue has an explicit artifact-count bound and
uses a bounded linear eligibility scan. Results remain in input order. Each
artifact failure remains local. explicit cancellation reaches active and queued
work while keeping completed results available. A Downloader accepts one batch
at a time. limits are per batch/instance, not a process-wide global service.

Transfers write unique tempfile paths, never a shared planned basename. Full
transfers hash while writing in <=64 KiB application slices. For eligible
artifacts larger than 10 MiB, the initial GET provides representation metadata.
Two to five subsequent requests write disjoint ranges into one file, which is verified
in byte order from the same handle. A strong ETag, when available, is sent with
`If-Range`. Without one, segmentation requires a manifest digest.
HTTP-client transport buffers remain library managed. Caps cover individual
artifacts and accepted batch body bytes, including failed work without refunds.
This is not a total RAM, network-wire-byte, or disk-space reservation guarantee.
Writes settle before final verification and before closing for orderly cleanup.
Completed temporary-file ownership is returned to the caller. owner drop attempts
removal. Dropping a batch future is not the documented orderly cancellation path.
signal its token and await the results. Durable cleanup/recovery still needs a
journal and owned-root lifecycle.

Transfer and test dependencies add 109 all-target lockfile entries
including development/platform dependencies. 56 new normal/build package nodes
are selected for the core on Windows x64. Axum is test-only. This is dependency
selection, not binary-size or performance measurement. The selected Windows TLS
backend excludes OpenSSL and the Rustls cryptographic backend. Reqwest still
selects rustls-pki-types for TLS data. Live HTTPS, proxy and HTTP/2 compatibility
remain untested by the HTTP loopback fixtures.

The executor waits for all download outcomes before installing ready requested
roots' dependency closures. Artifact failures block their owning packages and
dependents while independent work continues. Download-phase completion does not
require all requests to succeed. Checked and explicitly unverified outcomes stay
distinct, and only checked artifacts are cached. A future pipeline may install
ready packages while transfers continue.

Transfer and extraction are bounded parallel work. activation has one writer and
short lock/transaction scopes. A database transaction cannot atomically commit
filesystem, environment, registry, and external hook changes. Journal intent and
define recovery boundaries. Search/catalog data is rebuildable. installed state
and operation journals are durable records.

Portable installed state uses schema 2 under an explicit caller-owned root.
Stable generations and current links are implemented. Global installation roots
remain unimplemented.
The accepted [PowerShell subprocess design](docs/powershell.md) uses one lazy
session per package operation, Tokio with process-wrap supervision, a separate
control pipe and a Rust-owned lifecycle/journal. Stable generation paths and
current links are prerequisites for installation hooks. The explicit session
adapter and its basic Scoop context/helper subset are implemented and compared
against pinned upstream functions. The installer does not call this adapter yet.
The core bucket layout and transfer
choices above are implemented. their broader platform
compatibility and performance still need validation. Remaining decision points
and acceptance criteria live in PLAN.md.

## Search cache

Direct and cached search share a search-only metadata reader and result matcher.
Unrelated recipe fields are skipped through borrowed RawValue fields. no full
manifest validation or execution occurs. Matching includes names, qualified
names, and binary filenames/stems/aliases across architecture branches. Results
rank exact package-name matches, other package-name matches, qualified-name
matches, then binary/alias matches, preserving bucket and package scan order
within each tier. Descriptions are displayed but are not searched. Malformed
JSON is retained as a diagnostic.
invalid installation fields do not hide metadata. One reader enforces actual
read bytes across all selected buckets, incremental indexing and uncached
fallback.

Per-bucket databases live in `cache/search/<name>.redb`. State records include source
directory, inventory fingerprint, actual Git revision and schema. Schema 3 state
also records whether indexed manifests had diagnostics; older indexes rebuild.
Rows hold exactly one `Result<Fields, String>` instead of independent optional metadata
and diagnostic fields. Queries
and updates share row decoding/size guards. Git diffs force changed paths to be
reparsed even if stamps match. ordinary local edits use size/mtime/creation time.
Timestamp-preserving edits are not cryptographically detected. Mutable sources
must stay stable during a call. installation must reread and validate recipes.

Shared leases permit warm read-only searches. Exclusive leases protect writes
and database quarantine/removal. Metadata and indexed state commit together,
after changed sources are read. source changes/I/O failures preserve the prior
committed generation. Cache corruption recovers by quarantine/rebuild. Other
cache failures return notices and use fresh metadata. Source read limits remain
hard errors, including fallback. Named refresh opens only the selected bucket.

The 512 MiB database opening cap is separate from 2 MiB rows and a 128 MiB
aggregate encoded catalog cap, enforced before publication. The redb page-cache
budget is 8 MiB per opened bucket. inventory/decoded strings consume extra memory.
This is not a total heap/disk quota. Disk quota, quarantine garbage collection,
immutable source snapshots remain pending. The CLI uses this cached API and
reports incomplete results separately from cache notices. Core bucket mutation
does not implicitly build a search index. callers use explicit cache APIs.

## Checked artifact cache and staging

Cache layout is `artifacts/<algorithm>-<expected-hex>` under a caller-created
private root. Directory names are unversioned during development. Data formats
and report schema versions remain separate contracts. No URL,
header, filename or plaintext credential is stored as an identity. Identical
expected digests share blobs across sources. this is content reuse, not origin
or publisher authentication. Legacy MD5/SHA-1 have their existing weaknesses.
Missing/nightly/explicitly skipped checks bypass caching. no unverified freshness
is inferred. Use/refresh/bypass modes affect entries, not explicit root setup.
Future CLI no-cache should avoid constructing the cache altogether.

Cache hits verify the current requirement through EOF with the per-artifact cap,
rewind and return that same read-only handle. Corruption is an error. eviction is
explicit. Publication borrows a completed checked download, validates copied bytes
with a fixed 64 KiB buffer, syncs an owned same-directory temporary file and calls
tempfile's no-overwrite persistence. A valid concurrent winner is reverified. an
invalid one is never replaced silently. Copying preserves the original download
on failure and supports cache roots on another volume. It costs an extra read,
write and hash pass for a new entry. no throughput claim is made. File sync is
not a guarantee that a directory entry survives power loss. On some filesystems
persistence can leave an extra temporary hard link, recoverable as a partial.

Standard file leases (stable since Rust 1.89) allow shared cache instances across
processes. Recovery needs an exclusive lease and returns Busy without waiting for
active users. It scans at most the caller's budget plus one lookahead, removes
only ordinary files with reserved exact partial names and never recursively
removes a path. Completed blobs and unrelated names remain. Existing links,
junctions and other reparse points at checked roots/entries are rejected.
This is a private-root contract, not protection against a hostile process
concurrently replacing ancestors. Total cache quota and age eviction are pending.

`stage_package()` consumes open input handles in URL order, reverifies each
against the current plan and holds it through staging. It classifies `.zip`
case-insensitively, rejects known unsupported archive suffixes and preserves
other downloads as plain files. Plain files consume no extraction slot.
`extract_dir` selects a wrapper directory, including an implicit one, and strips
its prefix. `extract_to` adds a validated relative output prefix. Blank slots are
preserved. All entries are checked for unsafe paths/types, including excluded
ones. only selected files are decompressed. No permissions, links or attributes
from the archive are applied, and required integration capabilities remain in
the staging report for the future executor.

The zip crate owns archive parsing, header/overlap consistency, decompression and
CRC checking. Its public constructor has no directory allocation cap. A small
classic-ZIP envelope guard bounds entry counts and total variable metadata before
construction, fixes the archive offset to zero and rejects ambiguous end records.
ZIP64, split/encrypted/self-extracting ZIP, additional codecs, and Unicode names
are explicit pending extensions. Only Stored and Deflate are enabled using
`deflate-flate2-zlib-rs`, with no C compression toolchain. Windows-only `junction`
is test-only. its default admin feature is disabled.

Metadata, entry/node/path counts, depth, per-file/total expansion and input bytes
are bounded across a package. Output collisions include ASCII case aliases and
file/directory conflicts across archives and plain downloads. A fresh TempDir and
create-new files prevent overwriting existing payloads. Token cancellation is
checked during input verification and copying. Normal error/unwind/drop attempts
cleanup of owned staging data. Abrupt-exit staging cleanup is still pending.

Cache and staging perform blocking work and require caller-bounded workers.
Portable activation is a journaled single-writer operation. Public staging verifies
arbitrary File inputs independently. Internal install staging consumes owned
verified inputs and checks their requirement/length without another digest pass.
Windows protected handles exclude concurrent writers. Public inputs and inputs
on other platforms retain the stable-byte contract. These APIs do not run hooks,
activate packages or update state.

## Portable executor and authoritative state

The dependency-aware entry point takes explicit `InstallRequest` values and a
caller-supplied `LocalRepository`. `install/graph.rs` extends source binding with
bounded iterative dependency expansion, retained installed edges, source-conflict
checks and stable dependency-first outcomes. It uses the repository's existing
lookup/discovery policy. `InstallBatchReport` maps original requests to unique
package outcomes, including installed, reused, failed and blocked states.
The legacy dependency-free entry points keep their existing contract.

All required transfers settle before activation. Only closures of ready requested
roots contribute installation work. A failed package blocks dependents while
disjoint roots continue. Completed installations and checked cache entries are
retained rather than rolling back a whole graph. The installation package cap
also bounds expanded graphs. Artifact, edge and staging budgets remain separate.

Installed records have default-empty validated direct `PackageId` dependencies.
The existing schema-3 dependency-free records remain readable. Reuse compares
bucket identity and architecture, with canonical source-path matching for older
records lacking a bucket. Version strings remain opaque and are not compared for
unversioned dependencies. Retained recipe/edge metadata is authoritative for a
reused version, even after bucket recipes change. Every install path preserves
bucket context, including recipes without hooks.
Installed records also carry a default-false update hold. `InstallStore::set_held`
changes only the active generation's record under operation/writer leases and
atomic metadata replacement. Update resolution treats held packages as retained
nodes with their installed dependency edges, including when their bucket source
is unavailable. Replacement rechecks the active record under lock, so a hold set
after planning still prevents activation. Global and self-update holds are not
supported.

Captured prerequisite generations are rechecked under the operation lease before
dependent hooks or activation. The lease remains held until commit or rollback.
Dependency metadata precedes journal intent and survives recovery. Both uninstall
paths scan bounded installed records under that lease and reject installed
dependents before scripts or native mutation. Corrupt ownership records fail
closed. Recovery never reruns scripts. Hooks may not change the resolved dependency
list. Workers prepend the owned shim directory to child PATH and inherit committed
dependency environment values without changing process-global PATH. Recipe PATH additions
are persisted explicitly and merged with the caller's child-process PATH.

Activation, update and removal intents are stored in package-scoped journals.
Recovery retries each package independently, preserving unresolved payloads and
excluding uncertain packages from installed lookup. A pending update continues to
protect the old package's dependency edges. Removal first moves the package
container into its journal-owned transaction path; if Windows refuses that move,
its links and integrations remain active while unrelated batch targets continue.
The former shared activation journal is migrated on recovery.

The core `InstallStore` accepts a caller-owned root. CLI root selection uses
`--root`, `DOKAN_ROOT`, `%LOCALAPPDATA%\dokan`, then `%USERPROFILE%\.dokan`.
The CLI and core use the same selected root for installation and bucket storage.
Prefixes are `<root>/apps/<name>/current`, commands live in `<root>/shims`, and
package activation, update and removal journals plus leases live under
`<root>/state/install`, with the bucket registry and writer lease in `<root>/state`.
Recoverable bucket checkout work lives
in `<root>/state/bucket-transactions`. Reusable artifacts and search indexes live in
`<root>/cache`, and disposable bucket/install work uses `<root>/temp`.
Bootstrapped program files live in `<root>/bin` and are not claimed by `InstallStore`,
so they do not participate in initialization, recovery or package cleanup.
Shared top-level names are constants in `layout.rs`. Owners define their child names.
Only reserved installation namespaces are claimed. The explicit root and validated
control layout replace the root marker file. Initialization refuses occupied
apps, shims and persistence namespaces without established control state. Each
`apps/<name>/generations/<nonce>/` contains payload, one installed `manifest.json`,
schema-4 ownership/undo records and prepared commands. The manifest contains
validated hook changes and has one fingerprint in `install.json`. Versions
remain metadata. Verified current and persistence junctions are the only intentional
reparse points. Tree traversal skips recorded persistence links only after checking
their ownership. Saved data is never traversed during ordinary package deletion.

The operation lease serializes mutations and blocks automatic recovery during a
live script. The short writer lease covers state publication, never PowerShell
awaits or payload sync. Pre-install runs at its final generation path. Current is
published for environment expansion in that retained PowerShell scope. Installer
scripts run before native integrations, and post-install sees their applied effects.
A reversible integration journal precedes post-install. Successful worker teardown
and validated effective inputs precede final commit intent. Failed or interrupted
installation conditionally undoes native ownership while keeping persisted data.

The removal executor reads the stored installed manifest and context. Pre-uninstall
and uninstaller run before native removal. Post-uninstall runs after payload removal
from a worker whose working directory remains under temp/install. Environment
patches reflect conditional native undo. Purge intent is recorded only after
successful post-uninstall and teardown. Recovery preserves early interrupted
removal, finishes native deletion when started and never evaluates scripts.
Failed post-uninstall leaves saved data intact. Native publication/removal and
successful purge intents roll forward idempotently. Registry values retain exact prior type
and bytes, and uninstall restores them only while the recorded value still matches.
Persistence uses file hard links and directory junctions, retaining existing saved
data and `.original` defaults. Explicit purge is journaled independently of ordinary
removal. External script effects and power-loss durability are not transactional.
Preparation and operation workspace claims live in `state/install/workspaces`,
independently of installation-record schemas. Separate lease files remain outside
the trees they protect. Claims precede payload writes, and leases span preparation,
downloads and staging before activation takes the operation lease. Journal handoff
occurs under the writer and operation leases. Recovery settles journals first,
then tries workspace leases without waiting and removes only abandoned claimed
trees. Cleanup intent remains outside partially deleted trees. Current/retained
generations, persistence and journal-owned rollback data are never swept by absence
of a current reference. Unknown legacy nonempty work is preserved with a warning.
`reset APP` journals and reapplies the active generation's owned native
integrations without running recipe hooks. `reset APP@VERSION` selects an exact
retained local generation and restores its integrations without replaying hooks.
See [recovery](docs/recovery.md) for the process-crash boundary.

`install/update/` owns update planning and replacement lifecycle execution.
`update_requests` accepts typed named/all targets, explicit source availability,
options and cancellation. It never discovers configuration or refreshes buckets.
The CLI uses observable cancellable bucket refresh and ordered unavailable-source
entries so failed refreshes cannot install stale recipes or fall back elsewhere.
Local registrations remain local. New dependencies use registration priority,
installed dependencies retain source identity and architecture, and unchanged
packages keep their installed recipe/edges while their closure is checked.
Disjoint update-all closures may use different architectures. Shared nodes are
deduplicated across roots, including forced and nightly work. The operation caps
graphs at 1,024 packages and 16,384 edges and shares artifact/transfer budgets.
One common transfer/cache pipeline settles downloads before sequential staging
and dependency-first activation. Completed dependency updates are preserved.

`version.rs` provides bounded native comparison of the supported ASCII Scoop
version forms. Pinned upstream differential fixtures cover its numeric, textual,
separator, suffix and date behavior without assuming SemVer. Equivalent versions
are unchanged unless the root is forced, older candidates never replace newer
installations, and exact nightly versions always refresh uncached and unverified.
Stable/nightly transitions remain unsupported.

Replacement uses schema-1 `state/install/update.json`, independently of the legacy
schema-4 install/removal journal. Under the operation lease it revalidates the
entire installed snapshot, dependency generations, current link, commands and
environment ownership before hooks. Separate old/new sessions use stable paths
and `$cmd = update`, with old removal hooks/native deactivation/post-uninstall
before new install hooks/native publication/post-install. When removal hooks
exist, bounded `temp/install/update-<generation>/rollback` program copies exclude
all verified persistence references. Native rollback restores captured old files
before commit, while committed intent completes the new generation. Recovery
never reruns scripts or discards unresolved data. Shared saved data is never
rewound or purged. New environment undo records retain the initial baseline,
restore removed values conditionally and reject foreign ownership conflicts.

`retire-<package>.json` records deferred cleanup independently from active update
intent. Normally only active and immediately previous generations remain. Older
owned generations retire after commit. Explicit cleanup can retire every inactive
generation using the same intent, unlinking only recorded persistence mappings.
Locked obsolete files leave retryable intent without blocking installed-state
reads. The same package cannot admit another replacement until its pending
retirement clears. Current links and shim pairs use checked journaled
removal/publication, without claiming uninterrupted atomic visibility or
terminating running apps.
This does not provide command-wide atomicity, power-loss guarantees or rollback
of persistent data and arbitrary external script effects. Remote historical
version installation, global holds/updates and self-update remain deferred.

Rollback publication has its own durable phase so recovery can resume after old
commands/current have returned and candidate deletion is partial. Hook starts
and completions are recorded individually. Successful replacements save a new
UTC `updated_at` before commit, while rollback, recovery and unchanged reuse
preserve the selected generation's timestamp. Subsequent child sessions receive
committed dependency environment additions and removals, including conditional
preservation of foreign edits.

The install store's `shims/` directory holds lowercased native aliases and bounded
binary UTF-16 sidecars. One staged launcher per generation backs alias EXEs via
hard links.
Sidecars are published first, with generation-specific ownership fingerprints.
Removal verifies all aliases before deleting executable/config pairs. Conflicts
are rejected before transfers and rechecked under the writer lock. Changed files
are preserved and block recovery until ownership is reconciled.
Custom aliases have a separate install-state registry. Their fixed arguments,
launcher copy, sidecar, and any CMD/PowerShell wrappers are committed with
add/remove intent before live files change. Recovery publishes or withdraws them
idempotently and rejects files that differ from the recorded owner.

The launcher reads its adjacent config and starts the absolute native target with
inherited working directory, environment and console streams. It forwards fixed
arguments followed by the untouched UTF-16 caller argument tail and propagates
the exit code. Narrow Windows calls read the original command line and retain
the waiting shim while the target receives Ctrl-C/Ctrl-Break. The size-optimized
release launcher uses Windows bindings without Rust's standard library. The
existing junction crate is a Windows runtime dependency of the core.

Commands support owned payload EXE/COM, batch and PowerShell targets, plus
absolute external references and missing bare payload names resolved through the
caller's explicit PATH/PATHEXT. External files are referenced, never adopted or
removed. Fixed arguments substitute literal `$dir`, `$original_dir` and
`$persist_dir` values. PowerShell wrappers preserve pipeline input and literal
fixed arguments. Batch wrappers delegate to the Unicode native launcher, which
uses an explicit PowerShell engine or caller-selected command interpreter.
The versioned binary sidecar contains an absolute target and optional argument
prefix and suffix. Its little-endian header is `DK` and a 16-bit format version,
followed by those three NUL-terminated UTF-16 fields. The reader caps the entire
file at 64 KiB and rejects trailing data. Package and generation identity remain
in the install record.

Existing JSON sidecars retain their matching launcher until package replacement.
Schema-4 installed records include wrapper fingerprints and external-reference
identity. Incompatible development records fail without deleting data. Package
providers are inferred from owned shim fingerprints rather than a separate
selection registry. Install/update publication revalidates effective aliases
under the writer lock, keeps an existing provider selected for newly conflicting
aliases, and restores a retained provider when an active alias is removed or its
package is uninstalled. Explicit provider changes use a recovery journal. Custom
and foreign-file conflicts are preserved and rejected. Persisting the shim
directory on `PATH` and applying recipe `env_add_path` are separate operations.

`IntegrationTargets` supplies absolute shortcut and module directories. Missing
ordinary directories are created only when the corresponding integration is prepared
or published. CLI selection uses APPDATA for a dokan Apps Start Menu folder and
LOCALAPPDATA for `dokan/modules`, independently of core configuration selection.
Shortcut preparation uses Windows `IShellLinkW` and `IPersistFile` to save bounded
private `.lnk` files. Journaled publication never overwrites a destination and
removal compares the saved SHA-256. Module junctions point at their owning generation.
Each module package gets its own search directory and owned PSModulePath entry,
so removing one package never restores another package's stale path value.
Module unlinking retires the junction through a generation-specific temporary name
before deletion. Ordinary tree deletion never follows these external links.
Uninstall preserves foreign replacements. Update admission rejects changed ownership.
The existing install and replacement journals cover publication, rollback and recovery.

User PATH/PSModulePath changes track only entries dokan inserted. They retain raw
predecessor registry values, restore exact bytes when the whole baseline still
matches, and otherwise remove only matching owned entries. Existing entries are
not adopted. Whole-value env_set ownership conflicts remain errors. The Windows
dependency now enables COM, structured storage and Shell bindings, with no new
dependency packages or standalone shell process for shortcut creation.

Cookies are validated as bounded unquoted ASCII cookie-pairs before transfers,
marked sensitive, and passed through the downloader's origin-aware header policy.
There is no response cookie jar. Notes use an explicit PowerShell session request
after successful post-install and return through bounded captured stdout. Manifest
info preserves literal text and performs no expansion. Global integrations and
full Scoop compatibility remain deferred. See [common recipe integrations](docs/common-recipe-integrations.md).
The private sidecar format differs from Scoop's on-disk format. Incompatible development
installation data can be cleared manually. Migration and legacy-layout handling
are deferred until release. No installation data is deleted automatically.

PortableInstaller accepts explicit paths or already captured LoadedManifest values.
A captured-recipe caller can consume LoadedPackage::into_parts and move its
recipe through install_loaded without rereading it. The CLI uses install_recipes
to retain explicit bucket context as well. Input variants retain cached readers,
download owners or owned verified artifacts through publication and staging. Borrowed plans live through transfers,
then manifests move into the awaited blocking stage/state phase. Cache publication
constructs one plan per package. Cache errors preserve usable downloads. All
transfer outcomes settle before independent packages stage and activate.

Verifier Check pairs each borrowed expected digest with its inline hasher. The
large variant is documented and lint-expected to avoid a per-artifact allocation.
Loaded source enum values box the large manifest at the queue boundary. This
adds one allocation for a captured recipe rather than inflating every File variant.
Neither choice is a measured speed claim. Transfer, cache-copy and staging hashes
retain separate input-integrity contracts.

## Current evidence and limits

Development storage uses plain directory names. Incompatible development databases
can be reset or rebuilt without a migration contract. Schema checks remain in
place. Directory changes never automatically delete or adopt existing data.
Released-format migration design is deferred until after release.

The active Windows checkout has 512 passing tests (2026-10-28), including
bucket transactions, orphan workspace leases, repeated recovery interruptions,
installation, activation recovery and metadata/cache
regressions and the existing core/CLI suites.
These cover parsing,
local lookup, dependency graphs, digests, download names, verification policy,
streaming comparison, concurrent loopback transfers, cache corruption/leases/
recovery, real NTFS junctions, ZIP safety/resource limits, and the combined
download/cache/staging pipeline and installations in owned temporary roots.
Locked workspace tests pass on Rust 1.99.1 and Rust 1.90.0 for Windows x64, and all targets
check successfully on the minimum Rust 1.90.0 compiler.
Local bucket tests cover persistent ordering, native clone/refresh/removal,
local edits/commits, rewritten history, unsupported tree entries, budgets,
registry validation, writer leases and Windows junctions. They do not validate
live HTTPS/proxy compatibility or execute a Git binary.
The active CLI tests cover local manifest info, text/JSON broken-pipe classification and
discovery, portable installation and native command workflows. The native CLI
test installs a local-bucket ZIP, runs two aliases, preserves arguments and exit
status, checks conflicts, removes commands and reinstalls offline from cache. Catalog
tests cover nested priority, loose metadata shapes, locked-source cache hits,
Git/local changes, outdated formats, corruption, byte limits and NTFS junctions.

There is no CI or measured performance baseline for this active implementation
yet. Workspace strict Clippy passes. The existing
named-field test checks an authored fixture/list against a documented upstream
revision. it does not automatically discover changes to upstream schema.json.

## Internal artifact ownership

The install pipeline carries an internal owned artifact with its retained file,
verification requirement, outcome and temporary cleanup guard. Internal transfers
keep their handles, and cache lookup verifies protected readers once. Cache
publication consumes temporary-path ownership on a successful no-overwrite move,
retains the original input on errors and streams a verified copy across filesystems.
Internal staging checks the exact digest/bypass policy and byte length before
reusing the proof. Public File-based staging retains its independent digest pass.
Windows uses read/delete sharing to exclude concurrent writers. Other platforms
retain the existing stable-input assumption.

## Shared uninstall admission

The batch API retains one installation operation lease across hooks and callbacks.
Initial recovery and installed-record loading build reverse dependency edges and
admission generation snapshots. Each target rereads and validates its own current
record before journaling removal. Successful hook-free removals update edges in
memory. Hooks and uncertain errors rebuild live dependency metadata under the
writer lease without replacing the initial generation snapshots. Inventory errors
block remaining work with shared structured error sources. Ordinary missing or
required targets do not cause unnecessary full rescans. Removal journals, purge
boundaries and the standalone single-package paths retain their contracts.
