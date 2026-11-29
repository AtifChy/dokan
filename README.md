# dokan

A Windows package manager in Rust, with package operations in `dokan-core`, a thin
Clap CLI in `dokan-cli` and a standalone native launcher in `dokan-shim`.

## Installation

Prebuilt x86_64 Windows binaries are published on
[GitHub Releases](https://github.com/AtifChy/dokan/releases). Each release contains
`dokan-<version>-x86_64-pc-windows-msvc.zip` with `dokan.exe`, `dokan-shim.exe`,
`LICENSE`, `README.md` and `build.json`, plus `SHA256SUMS`.

Run the bootstrap installer. It needs no administrator rights and supports
PowerShell 5.1 or later:

```powershell
irm https://raw.githubusercontent.com/AtifChy/dokan/main/install.ps1 | iex
```

To pin a version while using the installer from `main`, invoke the downloaded
script block with `-Version`:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/AtifChy/dokan/main/install.ps1))) -Version 0.0.9
```

The installer downloads the archive, verifies `SHA256SUMS`, and places both
executables in `<root>\bin`, which it adds to the current user's `PATH`. It refuses
a non-empty `bin` it does not own, and refuses downgrades, unless `-Force` is
given.

| Option | Behavior |
| --- | --- |
| `-Version` | `latest` (default) or `X.Y.Z` |
| `-Root` | Explicit root, otherwise `DOKAN_ROOT`, `%LOCALAPPDATA%\dokan`, then `%USERPROFILE%\.dokan` |
| `-Force` | Replace unmanaged files, reinstall the same version, or downgrade |
| `-NoPath` | Leave the user `PATH` unchanged |
| `-Uninstall` | Remove both executables, the marker and the `PATH` entry, leaving root data |

`bin` holds installed program files, not a package namespace. Recovery, cache
cleanup, and any future root reset must leave it alone. `-Uninstall` keeps `apps`,
`shims`, `persist`, `state`, `cache` and `temp`, and warns when packages remain.

Release assets are protected by SHA-256 checksums only. Executables are not signed
yet, so SmartScreen may warn on first run. To build from source instead, see
[Development](#development).

## Shell completions

Generate a completion script for PowerShell or Nushell with
`dokan completions <shell>`. Suggestions come from the CLI definitions, not your
installed packages or buckets. Regenerate the script after upgrading Dokan.

In PowerShell, save and dot-source the script:

```powershell
dokan completions powershell | Set-Content -Encoding UTF8 .\dokan-completions.ps1
. .\dokan-completions.ps1
```

In Nushell, run these as separate commands:

```nu
dokan completions nushell | save dokan-completions.nu
use ./dokan-completions.nu *
```

To load completions at startup, keep the script in a stable location and add
the dot-source or `use` line with that path to your shell's profile or `config.nu`.
In Nushell, `^dokan` bypasses the imported declarations if you need to pass
arguments directly to Dokan. Use `save --force` to replace an existing script.

## Current functionality

Native ZIP staging supports classic and ZIP64 single-disk archives using Stored
or Deflate compression, including Unicode names. Windows ordinal case collisions
are rejected before output. Encryption, split archives, self-extracting wrappers
remain unsupported. ZIP64 directory counts and metadata are
bounded before index allocation. Unicode alias checks use Windows globalization
bindings, adding no dependency packages.

Native staging also supports TAR, tar.gz/tgz, tar.bz2/tbz/tbz2, tar.xz/txz,
tar.zst/tzst and standalone gzip, bzip2, xz and zstd streams. TAR links, sparse
files, global PAX records and conflicting PAX size overrides are rejected.
Decoded streams use owned temporary files before final path admission, so TAR
staging requires temporary disk space for the decoded archive and final output.
The total decoded-byte budget covers skipped data and compression trailers are
consumed before acceptance. XZ dictionary and Zstd window budgets default to
128 MiB per decoder. They do not claim a total process memory cap.
`tar` parses headers, `flate2` reuses the existing Rust zlib backend, `bzip2`
uses libbz2-rs and `lzma-rust2` supplies native XZ decoding. `zstd` uses bundled
zstd C code and the existing native C build toolchain. Only tests enable the
XZ encoder. No extractor executable or PATH discovery is involved.

Native 7z staging uses unmodified `sevenz-rust2` with COPY, LZMA/LZMA2,
BZip2, Deflate and PPMd decoding, including supported filters and encoded headers.
It uses one payload decoder thread and consumes all solid members before final
layout admission. Dokan checks paths, entry counts and decoded output, while
header allocation and dictionary policy remain upstream. Encryption, anti-items,
links and special entries are rejected. The crate is Apache-2.0 licensed and
uses native Rust decoders. Production disables its encoder and utility features.

CAB and MSI payload extraction use `cab` and `msi`. Cabinets support the native
backend's Stored, MSZIP and LZX decoding. Split cabinets and unsupported codecs
remain errors. MSI extraction reads Directory, Component, File and Media tables
and reconstructs the source tree under `SourceDir`, preferring long and source-side
names. Embedded cabinets are read from MSI streams. External cabinets and loose
files must be declared artifacts and pass the selected verification policy before
any decoding starts. Missing members, inconsistent sizes, directory cycles and
unsafe paths fail staging. No Windows Installer actions or custom actions execute.
These MIT-licensed Rust libraries add compound-file, encoding and LZX support.
Metadata read budgets apply during parsing. No extractor executable is required.

Inno Setup extraction uses the unmodified `inno` crate's streaming API. It extracts
embedded user-file payloads without running setup or Pascal code, including shared
payload locations. Default extraction selects `{app}`. Relative `extract_dir`
values select below `{app}`, while leading constants such as `{tmp}` select that
explicit virtual directory. Every streamed file reaches its checksum boundary.
Encrypted/split payloads, external slices, missing locations and unsafe paths fail
explicitly. The MIT/Apache-2.0 crate adds format parsing, codepage and checksum
support, including a second LZMA library version required by its dependency graph.
Decoder internals remain upstream. Tests use small non-executable local format
fixtures with compiler provenance and license notices.

Installer and uninstaller files execute before their manifest scripts. Relative
payload paths reject traversal and reparse points. Native files use the managed
process runner and honor `keep`. PowerShell files run in the retained session.
Arguments support scalar/list forms and literal directory, global and version
substitutions. Execution boundaries are journaled without automatic replay.

Command integration also supports batch and PowerShell wrappers, absolute
external targets and caller-selected PATH lookup. Wrappers retain ownership
fingerprints and external files remain references through update and uninstall.
Fixed arguments support `$persist_dir` as well as directory substitutions.
Script commands require the standalone launcher and explicitly supplied engines.

`info .\app.json --json` reads a local manifest without executing scripts or
downloading artifacts. Omit `--json` for readable output. The CLI also supports
bucket management, cached search, local/bucket `info` and `cat`, HTTP(S) manifest
draft creation, and standalone downloads from local manifests, registered bucket
packages, bounded Git history, or remote HTTP(S) manifests. Checked artifacts use
digest-addressed storage. Missing-hash, nightly,
and explicitly skipped downloads are retained separately by app/version/name and
are never reused as cache hits. `cache show` lists them and `cache rm` removes them.
HTTP(S) manifest URLs are fetched with a 1 MiB limit and at most five redirects.
Redirects must remain HTTP(S), contain no credentials, and cannot downgrade HTTPS.
`download APP@VERSION` reads the exact manifest from available history in a
registered Git bucket, scanning at most 10,000 commits. Local buckets and versions
outside the available Git history are not supported. Historical downloads do not
install the package.
The CLI also supports portable `install`, `list`, `prefix`, `status`, `uninstall`,
package `update`, inactive-version `cleanup`, and download cache `show`/`rm`.
Checked-cache listings group
human-readable sizes by app and version,
show unattributed files separately, and count shared blobs once in the total.
Text `info` uses an aligned, borderless summary with installed version, update
availability, manifest modification time, commands, environment, dependencies
and suggestions when known. `info -v` adds the manifest path, cached artifact
size and architecture-specific download/extraction details. It is read-only and
never probes remote servers. `info --json` retains its versioned report.
Use `cleanup --all` for all installed apps and `cache rm --all` to clear checked
and unverified downloads. Bare `cache` lists all cached downloads. `cleanup --cache`
also removes stale checked-cache references while preserving the active version and
blobs shared with other apps. Global cleanup is not supported. Bare `update` refreshes
managed buckets and lists available package updates without installing them. Use
`update --all` to apply all updates.
`status` checks installed apps against local manifests and fetches managed bucket
refs to report upstream changes without checking out bucket updates or rebuilding
search indexes. `status --local` skips remote bucket checks. Self-update and other
remaining declared commands return an explicit unsupported-operation error.
`which` resolves installed shims and commands on the caller's PATH. There is
no `plan` CLI command. CLI features are implemented directly in `dokan-cli` alongside
the relevant core capabilities and regression tests.

`reset APP` re-applies owned commands and native integrations from the active
generation without running recipe hooks. `reset APP@VERSION` selects an exact
retained local version and restores its owned integrations without running hooks.
`reset --all` reapplies integrations for installed packages.

`shim list [REGEX...]` and `shim info NAME` inspect package and custom aliases
without running targets or recovering installation state. Patterns are
case-insensitive Rust regular expressions. `shim add NAME COMMAND [-- ARG...]`
and `shim rm NAME...` manage custom EXE, COM, BAT, CMD, and PowerShell aliases
with durable ownership checks. When an installed package introduces an alias
already provided by another installed package, the new package becomes active
and the previous provider remains available. Updates preserve that selection,
keep newly conflicting aliases with their existing provider, and promote a
retained provider if the selected package drops an alias. Use
`shim alter NAME --provider APP` to select an installed provider explicitly.
Uninstalling a provider restores a retained alternative when one exists. Custom
and foreign shim conflicts and global shim management remain unsupported.

Select a PowerShell engine for installation, update and removal with
`--powershell PATH`, for example `dokan install app --powershell C:\Tools\pwsh.exe`.
An explicit path or executable name must resolve to an existing file before
package work. Without this option, the CLI prefers `pwsh.exe` and then `powershell.exe` on PATH.
A selected engine failure never triggers a retry with another engine. The same
selection is retained by generated command wrappers for PowerShell scripts.
Native extraction backends require no additional CLI switch.

The [read-only table guide](docs/read-only-tables.md) retains the implementation
reference for the active `tabled` renderer used by `list`, `bucket list` and
`bucket known`.

Root selection uses `--root`, then `DOKAN_ROOT`, `%LOCALAPPDATA%\dokan`, and
`%USERPROFILE%\.dokan`. Buckets and installation state share that selected root.
Package prefixes are `<root>/apps/<name>/current`. Native commands live in
`<root>/shims`. Journals and locks live in `<root>/state`, reusable data in
`<root>/cache` and disposable work in `<root>/temp`. Bootstrapped dokan
executables live in `<root>/bin` and survive package cleanup.

The `Updated` column in `list` uses the UTC timestamp saved before installation
or update commit intent, after any hooks have finished. Recovery and dependency reuse
preserve that timestamp. In `bucket list`, it uses the committer time of the
recorded Git revision, so an unchanged refresh retains the same date. Local
buckets and older records without a timestamp show `-`. The CLI displays dates
in the system time zone as `YYYY-MM-DD HH:MM`. Installed rows contain name,
version, source and updated date. Bucket rows contain name, source, discovered
manifest count and updated date. Counts follow catalog discovery rules, include
files with invalid JSON, and do not parse manifest contents.

`list`, `bucket list` and `bucket known` render rounded tables with colored
headers on terminal stdout. Redirected stdout uses uncolored ASCII borders and
headers at natural content width, preserving Unicode cell text and authored
line breaks. Only terminal output wraps to the detected width. Empty package
selections emit nothing, and an empty bucket list keeps its explanatory message.

Jiff is shared by core and CLI. Core enables Serde and standard-library support
for UTC metadata. CLI enables system-zone detection, filesystem zoneinfo and the
platform timezone bundle, which supplies IANA timezone data on Windows. The
lockfile includes `jiff-tzdb` and `jiff-tzdb-platform`. This adds timezone data
and Windows API bindings without requiring network access for date formatting.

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
integration capabilities. The portable executor installs explicit dependency
graphs with owned native EXE/COM commands, all six script phases, persistence
and user environment values. Core callers can also apply owned recipe PATH entries,
shortcuts and PowerShell modules, send validated cookies and capture expanded notes.
Shortcut and module destinations are explicit core caller options. The CLI selects
user destinations as described in [common recipe integrations](docs/common-recipe-integrations.md).

`BucketStore` now persists ordered registrations in `state/buckets.json` under an
explicit caller-supplied root. It registers external local directories by reference, or clones public
HTTPS/local Git sources using git2 without a Git executable. Managed buckets
support fast-forward refresh and removal, with protection for dirty, detached or
locally committed checkouts. Registry writes use an exclusive process lease and
atomic replacement. Journaled bucket add/removal rolls back before
registry commit and finishes private cleanup after commit, including after a
process crash. Git transfer/tree/workspace budgets are explicit. View the bundled known list with
`dokan bucket known`. Core callers explicitly refresh the derived search
index after source mutations. The CLI performs that orchestration.

Bucket refresh runs up to four independent Git workers for bare `update`, package
updates and `bucket update`. Core callers select the limit with
`BucketUpdateOptions::max_parallel_buckets`. One writer lease protects the batch,
and a coordinator publishes each successful registry update serially. Results
and package lookup retain registration order even when refreshes finish out of
order. Failed sources remain unavailable to package updates. Cancellation stops
queued work and waits for active workers, retaining completed publications.
The CLI indexes successful sources sequentially after the Git batch. Existing
per-bucket budgets still apply, so aggregate resource use grows with concurrency.
Four is an initial bounded default, not a measured optimum. Workers fetch and
fast-forward active checkouts directly through git2. Git handles object integrity
and tracked-file additions, modifications and deletions. Refresh creates no private
checkout copies, content fingerprints, directory-swap journals or retired trees.
Dirty, detached and divergent checkouts remain errors. Cheap repository-state checks
precede transfer, and the working-tree scan follows it, so concurrent buckets reach
the network together instead of queueing behind each other's scans. A dirty bucket
may therefore fetch before it is rejected. Transfer and fetched-tree
metadata limits still apply. Registry metadata is saved after Git succeeds.
A failed registry save leaves the checkout updated and reports failure. A later
successful refresh repairs metadata from HEAD. Interrupted checkout may leave a
dirty repository requiring manual attention. No automatic reset discards edits.
Debug logs report fetch, worktree-scan and checkout timings. See the
[local sync measurements](docs/bucket-sync-performance.md).

New HTTPS clones request depth 1. Local-file clones retain full history because
libgit2's local transport does not support shallow fetches. Refresh fetches use
the existing shallow boundary and retain connecting commits so fast-forward
checks can work. Existing full-history buckets are not converted or discarded.
Historical manifest lookup and deliberate history expansion remain pending.

Unpublished clones and registry temporary files live under `<root>/temp/buckets`.
`bucket add` handles Ctrl+C by cancelling Git callbacks and awaiting cleanup.
The next bucket mutation removes recognized abandoned clone/registry work under
its exclusive writer lease, with bounded traversal and rejection of links.
Read-only commands leave staging untouched. Connection/server waits can delay
cancellation until libgit2 invokes a callback. Once checkout publication starts,
the short registry commit finishes before returning. Removal work that can still
hold registered data stays under `state/bucket-transactions`, outside disposable cleanup.
Bucket mutations recover first. Core callers can also use `BucketStore::recover`.
Bucket reads report unresolved publication without performing recovery. Committed
cleanup can be retried without blocking reads or unrelated bucket changes.
Installation metadata replacement files use `temp/install`, with abandoned-file
cleanup protected by both installation leases. Claimed installation workspaces and
preparations have independent leases, so recovery skips live downloads and removes
abandoned work after settling journals. Recovery never fetches or reruns scripts.
Power-loss durability remains deferred. See [recovery](docs/recovery.md).
Existing development
`.add-*` leftovers under `buckets/` are not relocated or deleted automatically.

git2 uses bundled libgit2 with HTTPS enabled and needs a native C toolchain/zlib.
Windows HTTPS uses WinHTTP. SSH/libssh2 and vendored OpenSSL are disabled.
The core now searches modern, legacy and nested buckets through
`LocalRepository::search`. It decodes only names, opaque versions, descriptions
and binary filenames/stems/aliases, including architecture branches. Queries are
bounded case-insensitive Rust regexes. search never validates installation
recipes or runs hooks. Malformed JSON/read failures remain diagnostics alongside
valid results. Matching results rank exact package-name matches first, other
package-name matches second, qualified-name matches third, then binary/alias
matches, preserving bucket and package order within each tier. Descriptions are
displayed but are not searched. Terminal search and bucket tables color known
bucket names distinctly with truecolor when the terminal advertises support,
falling back to 256-color codes. Custom buckets share a neutral color. JSON and
redirected output remain uncolored. Flat manifests win over nested names. nested
ambiguity is an error.

`BucketStore::search_cached` uses redb (`std`) and postcard (`alloc`) for derived
per-bucket metadata under `cache/search/<bucket>.redb`. Warm searches enumerate file
metadata but never open recipe files. Git tree diffs and size/modified/created
stamps select changed rows to parse. rows and indexed revision commit together.
`refresh_search_cache` explicitly reconciles one bucket, independently of other
registrations, and `remove_search_cache` removes only its owned database file.
Core bucket add/update do not implicitly index. The CLI calls those cache APIs
explicitly after source changes.
Bare update, package updates and bucket update share one CLI source-refresh
routine. After bounded Git synchronization it reconciles available indexes in
registration order, including local registrations on all-source updates. A clean,
successfully refreshed managed bucket whose indexed revision is unchanged skips
manifest inventory and row validation. Missing, changed, malformed and local
indexes retain ordinary reconciliation and diagnostics. The optional core
`SearchCacheObserver` reports actual reconciliation and its result, while revision
hits emit no events. Cache failures remain qualified warnings.

Index maintenance uses `maintain_search_cache` and its observed variant to return
statistics, notices and diagnostics without constructing search matches. The
after-update variants accept a successful Git refresh record and can reuse its
unchanged, error-free index without an inventory walk. Existing refresh APIs retain
their search-report behavior for core callers.


Corrupt caches rebuild. unavailable/busy caches warn through returned notices and
fall back to fresh metadata scans. Source I/O failures abort publication, and a
source change during indexing preserves the committed cache. The file-stamp
policy detects ordinary edits, not deliberate edits preserving size/timestamps.
Future installation must reread/validate source. One bounded reader accounts for
actual source bytes across indexing and fallback. Cache schema 3 rebuilds older
rows. Its version is independent of manifest-info and artifact-plan report schemas.
redb has an 8 MiB page-cache budget per opened bucket, plus inventory/decoded
allocations. no total heap cap or performance claim is implied. Cache disk quota,
quarantine cleanup and immutable source generations remain pending.
Debug logs separate filesystem inventory time from index work. See the
[search benchmark](docs/search-performance.md) for a repeatable local comparison.

Planning parses expected MD5, SHA-1, SHA-256, and SHA-512 digests into fixed-size
arrays using `hex`, checks their encoding/length, and retains contextual errors.
Bare hashes mean SHA-256. Manifest info preserves the original strings. plan JSON
normalizes expected digests to `algorithm:lowercase_hex`.

`ArtifactVerifier` accepts byte chunks and verifies MD5, SHA-1, SHA-256, or SHA-512
using RustCrypto. Each instance borrows its plan requirement and enforces a caller
supplied byte limit. `finish()` returns a completed `Verified` result only after a
match, or retains the explicit unverified reason. `verify_reader()` checks a
blocking reader through EOF with a fixed 64 KiB buffer and contextual read errors.

The core `Downloader` now fetches HTTP(S) artifacts concurrently using one shared
Reqwest client, Tokio, and native TLS (Schannel on Windows). It bounds active
files/requests, requests per hostname, artifact counts, and body bytes. Each
transfer writes to a unique temporary file and returns a verified or explicitly
unverified result. Independent successes remain available when another artifact
fails. Manual redirects preserve the original local name,
reenter host budgets, reject HTTPS downgrades, and drop custom headers across
origins. Cancellation, timeouts, and system/disabled proxy selection are explicit.
Returned temporary files are deleted on owner drop. this is not a durable cache.
The caller supplies a Tokio runtime and private existing temporary directory.
Standalone `download` and the portable installer share these transfers. Artifacts
larger than 10 MiB with a known size and either a manifest digest or a strong
ETag can use two to five concurrent byte ranges, one per started 10 MiB up to
the cap. The terminal gauge shows a mini-bar per range, separated by spaces,
when there is room. Unsupported ranges fall back to a full
stream if no segment bytes have been written. Retries and resume are deferred.
Default tests use loopback HTTP servers only.

`DownloadOptions::max_active_files` limits concurrent requests, including ranges.
The defaults are ten globally and five per hostname, with a five-range cap per
artifact. Whole-file requests and
first ranges are scheduled ahead of additional ranges.

Read-only commands print no progress framing. All supported mutations share the
indicatif display: install, uninstall, bucket add/remove/refresh and bare update.
Bucket add renders live clone rows.
It shows Connecting to bucket before transport starts, then Cloning bucket on the
first transfer callback and Checking out bucket when files begin checkout.
One spinner stays active through receiving, indexing and delta resolution.
Checkout attaches its live row immediately below its heading.
Search indexing follows checkout before the final bucket-add summary. Local
registration skips clone phases. Refresh and removal show their actual cache work.
Install reports real Preparing, Fetching and Installing boundaries plus the
outcome-first summary with elapsed time.
Source refresh shows Syncing buckets when managed Git buckets are selected and
adds Updating search index only when a cache needs reconciliation. A transient
row identifies the bucket being indexed. Package updates then show Checking for
updates, followed by Preparing, Fetching and Installing only when packages need
work. These headings use `::` and stay in scrollback as written. Local-only
index maintenance ends with Source refresh finished.
Bucket synchronization uses one live row per bucket, with gauges for Git phases
that report object or file totals. Gauges reset for receiving, indexing, delta
resolution and checkout. Connection, preparation, validation and unknown totals
use spinners. Narrow terminals retain the existing compact text layout. Each row
commits as soon as its bucket finishes, in completion order, and keeps only its
final result and the time that bucket took. A failed bucket keeps a bare red
cross, with its full `error: name: reason` line printed directly beneath it.

Downloads use one aligned indicatif row per package, with a gauge for known
totals and accepted byte counts for unknown totals. Package announcements collect
labels without drawing. Waiting rows are formatted once with the final batch
width when the first transfer starts. Waiting and cache-only rows stay static,
and active transfer rows pause their ticker between queued artifacts. Installation
ticks only the current package row. This bounds ticker threads to active work.
Package and bucket rows share a 24-column minimum label area, a 20-column baseline
gauge and aligned detail/time columns. On wide terminals, active gauges reuse the
unused time column and its gap, expanding up to 28 columns while counters end at
the completed row's time-column edge. Longer counters consume that spare space
first, without moving the gauge's left edge or shrinking it below 20 columns.
Completed rows keep their separate size and elapsed-time fields. Unknown totals
without a visible gauge keep the baseline layout.
Longer names or opaque Unicode versions expand
the label area without truncation, using terminal display width.

Rows adapt to the current stderr terminal width. Elapsed time is omitted first,
then the gauge and its reserved space when the full grid no longer fits. Compact
rows retain complete labels and byte counts or statuses. Details move below the
label when they cannot fit alongside it. Text longer than the terminal width
wraps naturally rather than being truncated.

Actual script phases update the active package row through typed notifications.
Captured script stdout/stderr and warnings appear once after each package settles,
directly beneath its final check or cross. Each captured line has a `  │ ` prefix,
without a heading or added blank separator lines. Successful output has a dim
neutral bar and dim text. Failed output has a dim red bar and normal-brightness
text. Prefix styling resets before the content. Interactive text wraps at word
boundaries before the elapsed-time column, repeating the prefix on every continuation.
Long words split to fit. Authored line breaks and indentation are retained,
with CRLF preserved and soft wraps using the authored line ending. Non-UTF8 lines
remain unchanged and unwrapped. Empty captures add nothing, and redirected output
and stdout/stderr destinations are preserved.
Contextual operation errors use red prefixes with normal-brightness text,
directly beneath their failed row, including packages that are not installed.
Operation details start with `error:`. Installation errors retain qualified bucket
or file operands where needed, without repeating bare package names already
identified by typed errors. Warnings use dim neutral `│ warning:` lines beneath
completed results, including bucket cache refresh and cleanup notices.
Interactive runs suppress only the PowerShell
helper's generated Running/Done framing, and do not replay Installed/Uninstalled
or bucket confirmation lines after the rows. Recipe-authored text is preserved,
including text identical to helper framing. Script output remains bounded and
is not streamed live. One final summary follows all results and diagnostics,
separated by one blank line. Empty bucket updates print only
`No managed buckets to update (0.0s)`, without a phase or leading blank line.

Interactive endings name the action and actual result counts, such as
`Installed 1 package in 2.4s` or
`Installed 2 of 3 packages in 8.4s (1 failed)`. Package updates report only work
that happened, such as `Updated 1 package (2 new dependencies) in 5.1s` or
`Everything is up to date in 0.4s`, so zero counts and unchanged packages never
appear. Bucket additions/removals name the bucket. Elapsed time always uses
seconds to one decimal place. Singular/plural wording follows the counts.
Failure summaries retain a nonzero exit status and do not repeat failed-package
lists or print automatic retry commands.

Ctrl+C is acknowledged immediately as `:: Cancelling update…` before active work
has to finish. In redirected output it prints `error: operation cancelled`.
No index work, update discovery or package resolution starts after cancellation.
Cancellation during package work does not turn interrupted dependency checks into
`blocked` failures, and the installing phase is not shown when cancellation prevents
it from starting. Interrupted fetch rows are retained once, while unstarted cache-only
rows remain visible as cached work.
Completed bucket results and genuine errors remain visible; started buckets that
stop change to `cancelling` immediately, then are marked `− name cancelled`,
while targets that never started get no row.
Cancellation adds no result summary or repeated error line, and the command exits
nonzero. Ordinary operation headings end in an ellipsis to show that the phase is
in progress. Bucket refresh failures are counted separately from packages, so
`Updated 1 package (3 failed, 1 bucket failed)` never relabels a bucket as a
package. Indexing stops between buckets; a scan already in progress finishes
before cancellation is observed.

For installs and bucket clones, completion calls `finish_with_message` on the original ProgressBar. Finished
handles remain owned while concurrent downloads or diagnostic redraws continue,
as required by indicatif's MultiProgress lifecycle. At the next phase or command
cleanup, the native drawing remains in terminal history before those handles are
released. Successful rows show a check mark, while failed/cancelled rows show a
cross and an optional short reason. Installation failures retain the cross even
when no short reason is available. Cache-only rows commit with a cached label
at the installing boundary. Failed commands show an action-specific failure
summary, with counts when available. Bucket refresh instead removes each live row
and prints its result and any failure detail directly above the remaining live rows.
Update rows show the old-to-new version in their status detail, preserving the
shared detail column used by bucket and package rows.

Progress uses stderr and works with `RUST_LOG` unset or off. Redirecting either
stdout or stderr selects the existing plain reporting path, including helper
framing and original stdout/stderr destinations, without progress callbacks or
cursor-control output. A shared `MultiProgress`
coordinates tracing writes above the bars. Headings and completed native download
bars remain in terminal history. A command guard clears unfinished rows
without erasing those records. `tracing-indicatif` is
not required for this explicit download renderer. Transfer observers receive borrowed
labels, batch indices and numeric snapshots, never URLs, headers or payloads.
Package observers additionally borrow completed results, bounded script output
and diagnostics. Interactive installs show actual pre-install, installer and
post-install phases as indented child rows beneath each package. Hook rows retain
their elapsed time, show failure when the package hook fails, and include bounded
text returned by that script. Worker stdout/stderr and native-process output remain
package-level because their source cannot be reliably identified. Redirected output
keeps the plain reporting path. Reporting I/O failures are retained until authorized
work finishes, and never produce a successful summary. Expanded notes and
deduplicated suggestions from successful packages follow the elapsed-time summary.
Intermediate download snapshots are limited to ten per second per artifact.
Bucket observers apply the same interval before invoking the renderer, preserving
phase changes and final counts. Terminal redraws use a shared ten-per-second
target. Initial/final events are delivered separately. Transfer callbacks must return
promptly and must not panic. Dropping a batch future can stop notifications early,
so renderers must clean up their own transient state.

`dokan-terminal` owns the indicatif renderer, summaries, output wrapping and
coordinated tracing writer. `indicatif` enables `unicode-width` for terminal
alignment and disables default features, including WebAssembly timing. Its
`in_memory` feature is test-only for deterministic renderer checks. The core has
no terminal dependencies. Rayon and async adapters are disabled.

`ArtifactCache` stores checked artifacts by algorithm and expected digest under an
explicit private root. A bounded sidecar index associates blobs with app/version
and filename references without changing digest-based deduplication. Removal
deletes a shared blob only after its last reference is removed. Full cache removal
also clears valid older unattributed blobs. Hits are reverified and returned as
rewound read-only handles. Publication copies into an owned temporary file,
verifies and syncs it, then persists without overwriting an existing entry.
Refresh/bypass modes, explicit eviction, shared process leases, and bounded
orphan-partial recovery are core APIs. Missing-hash/nightly/skipped artifacts
bypass caching. No freshness policy is implied for mutable URLs. Cache entries
are rebuildable, not installed state. File-content sync does not guarantee
directory durability after power loss.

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

Recipes with explicit dependencies can use all six script phases: `pre_install`,
`installer.script`, `post_install`, `pre_uninstall`, `uninstaller.script` and
`post_uninstall`, alongside native commands, persistence, user env_set and recipe
PATH entries, Start Menu shortcuts and PowerShell modules. Native EXE/COM `bin`
entries support aliases and fixed arguments. Validated cookies reach artifact
requests and expanded notes return through captured output after post-install.
Native installer files/arguments and unknown execution extensions remain unsupported
and fail before transfer.
`install_loaded` consumes captured manifests without rereading changed recipe files.

`PortableInstaller::install_requests` accepts `InstallRequest::Package`,
`Manifest` and boxed `Captured` recipes plus an explicit `LocalRepository`.
The active CLI uses this dependency-aware path. Existing `install`,
`install_loaded` and `install_recipes` APIs retain their dependency-free contract.
The expanded graph is limited by `InstallOptions::max_packages` (64 by default),
with the existing 16,384-edge resolution limit and artifact/transfer/staging limits.
Dependencies use normal registered-bucket priority, including dependencies of
local roots. Suggestions and implicit extraction helpers are not installed.

`InstallBatchReport` separates original request results from unique package
outcomes in dependency-first order. Duplicate roots share one package outcome.
An installed dependency is reused when its bucket identity and architecture match,
regardless of the current recipe version. Older records without bucket identity
require a matching canonical source path. Reused generations follow their retained
installed dependency records, not newer bucket recipes. Explicit requests for an
already-installed package still fail rather than updating it.

Preflight and transfer failures block affected requested closures. Unneeded
dependencies are not activated. Every transfer settles before installation, and
independent ready roots continue after another root fails. Successfully installed
dependencies remain installed if a later package fails or cancellation occurs.
Checked downloads remain cacheable. Hook changes to planned dependencies are rejected.

Installed records retain validated direct dependency identities. Before hooks or
activation, dependency generations are checked under the operation lease, which
remains held through the package lifecycle. Removal checks installed dependents
before scripts, deletion or purge. Remove dependents first, in command operand
order. No force removal or automatic dependency cleanup is added.
Hook workers receive the root's shim directory in their child PATH and committed
dependency environment values. Recipe `env_add_path` entries persist in the selected
user environment. The parent shell is unchanged. CLI output distinguishes reused dependencies from new installations, and
any failed requested root retains a nonzero exit status. `--independent`
and version constraints remain unsupported.

Install failures identify the requested operand and list the actual unsupported
manifest fields, such as `app: unsupported features: innosetup`.
Each failure is reported once and the command exits unsuccessfully. The resolved
manifest path is retained in CLI debug diagnostics. The three features used by
`bat` now execute through the installation lifecycle.

### Package updates

`dokan update APP...` and `dokan update --all` refresh managed
buckets once, explicitly maintain search indexes, and update complete dependency
closures. Local-directory registrations remain local. Failed registrations stay
unavailable for that command, preventing stale lookups or fallback to another
bucket. Unaffected closures continue, and any refresh or requested-closure failure
produces a nonzero exit status. Bare `update` refreshes sources and lists newer
versions of installed packages without installing them. If a bucket refresh fails,
the check skips apps from that bucket, lists updates it found from other sources,
and exits nonzero with an incomplete-check summary. Nightly packages are shown
with freshness unknown. Use `update --all` to apply available updates.

`dokan status` checks installed app versions and whether managed buckets have
upstream commits. It fetches remote refs but does not check out bucket changes or
maintain search indexes. Use `status --local` to skip remote checks and compare
against the existing local manifests only.

Core callers use `PortableInstaller::update_requests` with an explicit store,
repository, `UpdateRequest` targets, `UpdateOptions`, execution settings and
cancellation token. The core never refreshes sources or discovers configuration.
Reports separate original requests from unique updated packages, newly installed
dependencies, unchanged packages, failures and blocked work. Sources and installed
architectures are preserved, including disjoint architectures in update-all.
Unchanged packages use their retained recipe and edges while their dependencies
are still checked. Graphs allow 1,024 packages and 16,384 edges, with operation-wide
artifact/transfer budgets and sequential bounded staging and replacement.

Normal updates accept newer versions. Comparison-equivalent versions are skipped,
and an installed version newer than its source remains unchanged. `--force`
reinstalls equal versions for explicitly requested roots and rejects downgrades.
The bounded native comparator follows the pinned Scoop comparison fixtures for
ASCII letters, digits, `.`, `-`, `_` and `+`, including numeric and date builds.
It preserves original strings and rejects unsupported forms, excessive input and
signed 64-bit numeric overflow. Exact case-insensitive `nightly` packages always
refetch with unverified provenance and cache bypass. Stable/nightly transitions
are unsupported. `--no-cache` and `--skip-hash-check` apply across the closure.

All required downloads finish and verify before replacement starts. New payloads
are prepared privately while the old generation remains active. Under one
operation lease, replacement revalidates the installed snapshot, source,
architecture, dependency generations and owned integrations. Separate old/new
PowerShell sessions use `$cmd = update`. Old pre-uninstall/uninstaller scripts run
before native deactivation and post-uninstall, followed by the new pre-install,
installer, native publication and post-install phases with awaited teardown.

When removal hooks exist, a bounded temporary copy protects old program files.
It excludes every recorded persistence reference. Before commit, recovery restores
owned native state and captured program files. After commit, it completes the new
generation. Scripts are never replayed and unresolved recovery data is retained.
Saved data is never copied, rewound or purged on update failure. Environment undo
keeps the original pre-install values across successive updates, conditionally
restores removed variables and rejects conflicting foreign ownership.
Later hooks inherit committed dependency values and removals without changing
the parent process environment.

Normally only the active and immediately previous generations remain. Older
generation cleanup has separate durable intent. `cleanup APP` removes all inactive
owned generations, including the retained previous generation, without running
hooks or deleting saved data. Cleanup failure leaves retryable intent and does not
remove the active generation. Sharing violations remain recoverable failures.
Updates do not promise uninterrupted atomic visibility, terminate running apps,
roll back a whole command or undo arbitrary external script effects. Completed
dependency updates and downloaded cache entries survive a later failure or
cancellation. Removed dependencies remain installed.

`depends APP` prints the resolved dependency closure in install order as a table.
`home APP` opens the manifest's HTTP(S) homepage in the Windows default browser.
`export` writes installed apps and registered buckets in Scoopfile JSON format;
`--config` is accepted but configuration is omitted. `import PATH` ignores any
configuration section, adds listed buckets before importing apps, and preserves
successful work when another entry fails. Existing apps from the same source are
skipped. `hold APP...` and `unhold APP...` persist update holds on installed
packages. Holds survive process restarts and Scoopfile export/import. Named,
all-app and forced updates do not replace held packages; held dependencies remain
usable at their installed generation. `--global` holds, global installs and
automatically generated historical manifests are not supported.

Output shows old-to-new versions for changed packages. Summaries count only
updates, new dependencies and failures, including blocked work. An update with
nothing to do prints `Everything is up to date`. Quiet mode retains recipe
output, warnings, errors and the summary while hiding progress and routine
notices. Historical installation, global installation, `--independent`, cache
age/quota policies and self-update remain deferred. No additional crates are
needed for this slice.

The root supplied to `InstallStore` contains:

```text
private-root/
  bin/
    dokan.exe
    dokan-shim.exe
    installed.json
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
  persist/<package>/
  buckets/<name>/
  state/
    buckets.json
    buckets.lock
    bucket-transactions/
    install/
      operation.lock
      lock
      journal.json
      transactions/
      workspaces/
  cache/
    artifacts/
    search/<bucket>.redb
  temp/
    buckets/
    install/
```

The selected parent may already contain buckets or unrelated files. The explicit
root and validated `apps`, `shims`, `persist`, `state`, `cache` and `temp` namespaces
identify the store. `bin` is written by `install.ps1` and is not an `InstallStore`
namespace, so it does not affect initialization or recovery.
There is no root marker file. Initialization refuses occupied installation
namespaces without an established control layout. Schema-3 records retain the installed
recipe fingerprint, shim ownership, persistence mappings and
conditional environment undo data. Versions remain opaque metadata. Development
roots with incompatible records can be reset manually. Migrations remain deferred.

Each generation keeps one `manifest.json` containing the final validated recipe.
Hook changes replace the captured recipe atomically before native commit intent,
and `install.json` stores its single `manifest_sha256` fingerprint.

Hooks run after extraction at a stable generation path. An operation lease blocks
concurrent recovery while the short writer lock remains available. The current
path exists when `env_set` expressions expand in the retained PowerShell scope.
Rust publishes registry values and then persistent file hard links or directory
junctions. Existing saved data wins and packaged defaults receive `.original`
backups. Ordinary uninstall preserves data under `persist/<package>`. Use
`uninstall --purge` to remove it. Environment removal restores captured prior
values only when the package still owns the current value.

The CLI prefers `pwsh.exe`, then `powershell.exe` on PATH, without retrying a failed
script on another engine. Core callers supply the engine, environment and registry
target explicitly. `winreg` is a Windows-only registry dependency with default
features disabled. PowerShell retains its own recipe console formatting, and the CLI
forwards bounded raw output once per package. Open a new shell for persisted environment
changes. Existing parent shells cannot be updated by a child executable.

For an existing PowerShell shell, dot-source `scripts/dokan-refreshenv.ps1` and call
`Refresh-DokanEnvironment` to import current registry values into that session. This
opt-in helper overlays persistent variables without removing session-only variables;
it rebuilds `PATH` from machine and user registry values and retains process-only
PATH entries. A new shell remains the simplest way to receive environment changes.

Installation runs pre-install and installer scripts before native integrations,
then post-install with current, shims, environment and persistence available.
Each operation retains one PowerShell session and the final validated recipe.
Removal uses that installed recipe even when the source bucket changes or vanishes.
Pre-uninstall and uninstaller scripts run before native removal. Post-uninstall
runs after payload removal and before optional purge, with saved context and a
working directory outside the payload. The CLI awaits cancellation and teardown.

Interrupted scripts are never replayed. Failed install preparation conditionally
undoes native effects while keeping saved data. Failed early removal scripts keep
the installation. A failed post-uninstall leaves the package removed and saved
data intact, even with --purge. Native commit and successful purge intents recover
without script execution. Arbitrary external script effects cannot be rolled back.
Native installers, historical version installation, global environment changes and mutating helper dispatch remain pending.

Build both executables and keep `dokan.exe` and `dokan-shim.exe` together:

```powershell
cargo build -p dokan-cli --release --locked
cargo build -p dokan-shim --profile shim-release --locked
Copy-Item target/shim-release/dokan-shim.exe target/release/dokan-shim.exe
```

On Windows, a successful interactive install adds the selected root's `shims`
directory to the current user's persistent `PATH`, matching Scoop's shim behavior.
The change is idempotent and broadcasts the standard environment-change
notification. It is retained after package uninstall so other commands under that
root remain available. Use `Refresh-DokanEnvironment` in an existing PowerShell
shell or open a new shell to pick up the change. Noninteractive installs leave the
registry unchanged.

The CLI finds the launcher beside itself. Core callers supply its absolute path
through `InstallOptions::shim_launcher`. The `shim-release` profile uses narrow
Windows bindings without Rust's standard library or a JSON parser. Existing
`junction` support is now a Windows runtime dependency for current links.

One launcher copy per generation backs the command EXEs through hard links.
Adjacent binary UTF-16 sidecars hold only the absolute target and optional fixed
argument text before and after the caller's arguments. The launcher preserves
the working directory, environment, valid console streams and target exit code.
Native aliases and script wrappers support literal `$dir`, `$original_dir`, and
`$persist_dir` substitutions. Dokan's on-disk `.shim` format is private and
differs from Scoop's.

Existing JSON shim pairs keep working with their original launchers until a
package update or reinstall replaces the pair. Do not swap the alias executable
in place.

Conflicting command names fail before downloads and are checked again under the
activation lock. Uninstall verifies ownership before removing commands.

Missing artifacts download concurrently. Every outcome settles before successful
independent packages stage and activate. A failed artifact blocks its own package.
Successful downloads remain cacheable even if another artifact blocks that package.
Cache bypass avoids constructing ArtifactCache. Verification skip remains explicit
in installed records. Blocking preparation/cache/staging/state phases run on
bounded, awaited blocking workers.

Journal intent precedes activation/removal. Recovery reconciles matching intent
under the short activation lease. Tests cover abrupt exits at each recorded
boundary, partial deletion, locked Windows files, corruption and junctions.
Claimed orphan preparations and operation workspaces recover after journals
settle, with separate leases protecting live work. Power-loss durability remains
pending.

The portable executor reuses existing core dependencies. The CLI uses Tokio for its installation
runtime and Ctrl-C cancellation. Bucket add and refresh also use awaited blocking
workers with Ctrl-C cancellation.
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
native helper dispatch and native installer files remain pending. Installation
and removal connect all script phases, persistence and user environment settings.
Recipes requiring unsupported native integrations still fail explicitly.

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
  HTTP(S) sources and digest syntax are checked during planning, while manifest info
  remains tolerant.
- Hash extraction `mode` and algorithm enum restrictions.
- Array uniqueness and some minimum-length constraints.
- The uninstaller `oneOf` requirement for `file` versus `script`.
- Exact `additionalProperties` rules and properties allowed in each context.
- Arbitrary object values: `cookie` and environment maps currently require strings.
- `null` handling and binary/persist tuple limits differ from the schema.

`LoadedManifest::manifest()` exposes typed source data, including cookies,
`$schema`, and comments. These source-only properties are not repeated in the
manifest-info report. `LoadedManifest::document()` retains original JSON values,
but not source whitespace or key order. Inputs are limited to 1 MiB.

Manifest-info JSON uses schema version **2**. Downloads contain URL/hash lists.
`installation` contains effective settings for `default` and each architecture.
Architecture properties inherit root values individually. objects replace whole
properties rather than merging their members. `unknown_fields` contains extension
paths. Normalized reports include license, binaries, persistence, environment and
extraction settings, shortcuts, scripts, suggestions, notes, modules, and update
recipes. Report schema versions describe dokan output, not the Scoop input format.

## Diagnostic logging

The core uses `tracing` macros with levels chosen for the event:

- `INFO` reports bucket/search operations, download summaries, staging, hooks and activation/removal.
- `DEBUG` explains cache decisions, validation, process setup and throttled Git progress.
- `TRACE` includes individual download request dispatch.
- `WARN` reports interrupted installation state requiring recovery.
- `ERROR` reports cleanup failures that cannot be returned to the caller.

Returned operation failures are printed once by the CLI. The core never
initializes a subscriber, reads logging configuration or prints diagnostics itself. Async operations and installer blocking workers retain
the caller's logging context. Events omit URLs, headers, recipe text and payloads.

The CLI accepts plain levels such as `RUST_LOG=debug` and module-prefix filters,
writes timestamped diagnostics with source labels to stderr and defaults to
disabled diagnostics. Terminal output uses ANSI level colors. Failed installs
include resolved manifest paths only in debug diagnostics. Batch completion logs
say `Installation finished` with success/failure counts, and empty transfer
batches do not announce downloads. File logging is deferred.

For operational messages without dependency debug output, use:

```powershell
$env:RUST_LOG = "warn,dokan=info"
```

Use `warn,dokan=debug` for dokan internals. Plain `debug` also enables debug
logging from dependencies.

Git bucket logs identify cloning/fetching, checkout and completion at INFO.
Tree checks and readable progress use DEBUG. Progress shows receiving/indexing/delta percentages, counts and byte
sizes such as `18.4 MiB`. Checkout reports completed/total steps. `bytesize`
handles byte formatting without optional features or transitive dependencies.
Callback progress is throttled to once
per second, plus initial and completion reports. These are phase counters, not
an overall percentage or ETA. Connection/server waits do not produce heartbeat
messages when libgit2 has no new progress to report.

## Development storage policy

Storage directories use plain names: `apps/`, `buckets/`, `shims/`, `persist/`,
`state/`, `cache/` and `temp/`. Shared top-level names are constants in `layout.rs`,
and each owner defines its child names. Format/schema versions stay in the data,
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
cargo +nightly fmt --all --check
cargo clippy -p dokan-core --all-targets --locked --offline -- -D warnings
```

The internal installer retains verified artifact owners through cache publication
and staging. Same-filesystem publication moves the owned file without copying its
payload. Cross-filesystem publication makes one independently verified streamed
copy. Cached readers are verified once. Internal staging checks proof identity and
byte limits while retaining all archive and extraction checks. Public file-based
staging and borrowed cache publication keep independent verification. Windows
internal handles exclude concurrent writes while allowing rename/delete. Other
platforms retain the private-directory and stable-input requirement.

See [owned artifact measurements](docs/artifact-ownership-performance.md) for the
copy/verification accounting and the local publication benchmark.

`PortableInstaller::uninstall_many` shares one operation lease and validated
dependency inventory across a removal batch. Selected dependents are removed
before their dependencies. Argument order breaks ties among ready targets.
Unselected dependents still block removal, failed dependents remain blockers and
independent work continues. Reports retain request order, and duplicate canonical
targets receive explicit errors. Hooks and uncertain failures refresh the inventory.
Observers run while the batch holds its operation lease. The CLI uses this batch
API, while existing single-package APIs keep their behavior.

See [batch uninstall measurements](docs/batch-uninstall-performance.md) for the
local single-call/batch comparison and dependency-inventory behavior.
