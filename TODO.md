# Implementation checklist

Progress reviewed 2026-10-27. initial scaffold: `51f44f8`. Status is based on this
checkout, not earlier conversation claims, ignored `work/` projects, or other
copies of dokan.

Checked items describe implemented behavior. An unchecked item is unfinished,
including partially implemented features. Parsing a field does not implement its
installation behavior. Keep this file as the single completion checklist.
[PLAN.md](PLAN.md) gives ordering and acceptance criteria.

## Workspace and existing behavior

- [x] Rust 2024 workspace supporting current stable Rust.
- [x] Separate `dokan-core` library and `dokan-cli` executable.
- [x] Separate native `dokan-shim` launcher and shared sidecar data from the CLI and engine.
- [x] Separate terminal progress/output rendering into `dokan-terminal`, keeping command orchestration and subscriber setup in the CLI.
- [x] Use directory-based `mod.rs` roots for modules with child files.
- [x] Shared dependency versions and committed Cargo.lock.
- [x] Use unversioned development storage directory names. Keep schema versions in data.
- [x] Keep storage file/directory names and temporary prefixes in module constants.
- [x] Core uses Serde/serde_json and thiserror. CLI uses Clap derives.
- [x] Generated CLI help and version handling.
- [x] Keep local manifest reporting under `info`; the development `inspect`
  subcommand was removed.
- [x] Explicit operation failure for commands whose execution is unimplemented.
- [x] Typed core/CLI errors and stdout/stderr separation.
- [x] Display readable Windows drive paths in CLI text/errors while preserving operational and machine-readable paths.
- [x] Display original installation operands directly, report exact unsupported fields, retain manifest paths in debug logs and avoid duplicate failure summaries.
- [x] Broken-pipe handling in the CLI entry point.
- [x] Emit core tracing macros at operation boundaries with async/blocking context and privacy regressions.
- [x] Configure CLI level/module filtering and stderr diagnostics with terminal colors.
- [x] Classify operation milestones as INFO, internals as DEBUG/TRACE, recovery as WARN and unreturned cleanup failures as ERROR. Test filtered context, privacy, JSON output and single error rendering.
- [x] Log Git clone/fetch/tree/checkout phases with throttled transfer and checkout counters.
- [x] Format Git progress with phase percentages, counts and readable byte sizes.
- [x] Render package-row downloads with indicatif: one aligned row per package announced before dispatch, a gauge for known totals, accepted bytes for unknown totals and shared tracing output coordination. Keep progress independent of diagnostic filtering and hidden for redirected stderr.
- [x] Test progress byte/outcome identity, redirects, cancellation, throttling, cache reuse, invalid-UTF8-free labels and virtual-terminal logging/cleanup.
- [x] Throttle bucket observers before rendering, format waiting rows once per batch, tick only active work and preserve failed install marks without short reasons. Cover dense callbacks, static queued/cache rows and batch reuse without timing assertions.
- [x] Show bucket connection feedback before transport starts, followed by clone and checkout steps. Preserve cancellation and failure cleanup before the first transfer callback.
- [x] Keep one spinner across clone transfer stages and attach checkout rows within the same callback, preserving their message through heading and diagnostic redraws.
- [x] Coordinate all mutation results, diagnostics and per-package captured script output through indicatif, with one final summary and no duplicate interactive confirmations. Preserve redirected plain output and authoritative failure status.
- [x] Keep diagnostics, summaries, progress rows, tables and info values on their original logical lines. Preserve explicit newlines and let the terminal handle display overflow.
- [x] Report actual hook boundaries and bounded script-returned text on the control pipe; render install hooks as indented timed child rows with their attributed output. Keep native-process output package-level and preserve redirected output. Suppress only helper framing through explicit caller options, retaining compatibility defaults.
- [x] Share an adaptive batch label/bar/detail layout targeting up to 120 columns, with a shared 24–40-column label (12+ below 100 columns), a 2-space label gap, a gauge up to 40 cells hidden under 8 cells, middle-truncated filenames and versions, and unbroken package names.
- [x] Show percentage, received bytes, smoothed transfer speed and ETA in active batch fetch rows as terminal width allows, keeping committed rows unchanged.
- [x] Collapse multi-package fetches into a height-capped live dashboard with aggregate package bars, indented multi-file tree child rows shared across dashboard and detailed/verbose fetch modes, and a single-line phase summary. Show completed package counts beside Total with byte-weighted progress, combined speed and the longest active ETA. Keep failures visible and single-package or verbose runs detailed.
- [x] Format bucket sync, bucket add, install, update and removal rows onto a shared 80-column rail with a fixed col 60 status column and flush-right elapsed/size edge, preserve registered bucket order while syncing concurrently, show a live `0.1s` elapsed timer on active package, bucket and transient phase spinners when the status fits before the time column, emit `extracting` / `activating` / `linking` statuses while preserving `updating`/`reinstalling` verbs after hooks, hide routine hook/script stdout on clean success unless `--verbose` or failure, use live `::` phase headings with animated dots that settle with elapsed time for discovery and preparation phases, and separate major sections with one blank line by default.
- [x] Print the optional :: Summary block (with sorted failed and warned package names) only when failures or warnings exist, after Notes and Suggestions, formatting durations of one minute or more as minutes/seconds or hours/minutes.
- [x] Expose a long-only --verbose flag on install and update to retain per-package fetch rows and successful hook timing rows (conflicting with --quiet on update).
- [x] Redesign `cache rm` and `cleanup` output with aligned interactive rows, freed byte totals, `--all` cache summary, and clean redirected wording while keeping `cache show` unchanged.
- [x] Reserve heading timers for phases without nested progress or result rows. Keep `Cleaning up packages` untimed and show the total duration in the cleanup outcome.
- [x] Expand standard active gauges into unused elapsed-time columns on wide terminals, up to 28 columns, keeping their left edge fixed and counters aligned with completed timing. Preserve the 20-column minimum and existing narrow/unknown-total layouts.
- [x] Adapt package and bucket rows to terminal width, hiding time before the gauge and preserving full labels/details in compact rows. Render captured output beneath its completed package row without headings or added blank separators. Use dim neutral bars and text for success, and dim red bars with normal-brightness text for failure.
- [x] Render contextual mutation errors with dim red vertical prefixes and dim text beneath failed rows, aligning top-level diagnostics, captured script output and unheaded hook output with the row's 2-space gutter while keeping headed hook output in its 4-space child gutter. Preserve plain redirected errors. Use `error:` for removal details without duplicating the package label.
- [x] Wrap interactive script output, errors and warnings before the elapsed-time column with repeated styled prefixes. Respect terminal width, authored line breaks, Unicode display widths and CRLF, retaining non-UTF8 lines unchanged and preserving redirected output.
- [x] Standardize interactive installation errors with `error:` and necessary source context, and place compact bucket warnings beneath completed rows without changing successful mutation outcomes.
- [x] Commit finished rows as immutable aligned lines in batch order with green check marks, red ✘ cross marks, reasons, sizes and per-row timing. Keep orphan-free cache-only rows and detach finished handles before later headings.
- [x] Share structured outcome-first endings across implemented mutations, with actual counts, singular/plural wording and one-decimal elapsed seconds. Separate the footer with one blank line, omit legacy Done/retry text, and show only one line for empty bucket updates.
- [x] Show one animated `:: Updating search index` heading during source refresh and bucket addition. Settle it with the elapsed time when space permits. Omit per-bucket search indexing rows and idle phases.
- [x] Indent all interactive search-index warnings and continuation lines by three spaces to align the bar with the text of `:: Updating search index`.
- [x] Allow `dokan config header_gap false` to remove the default blank line between interactive progress sections.
- [x] Use a shared named/batch-keyed live-row store for package lifecycle, bucket operations and sync. Append results with failure details without replay, including on clipped viewports, and clear unfinished rows on interruption.
- [x] Show phase-specific bucket-sync gauges on each existing parallel refresh row, retaining spinners for unknown totals and preserving compact layouts and final discovery history.
- [x] Commit each refresh row as its bucket finishes, in completion order, with that bucket's own time and its `error: name: reason` line directly beneath a failed row.
- [x] Stop update, bucket update, install and uninstall after Ctrl+C. Acknowledge update cancellation immediately, mark active bucket rows as cancelling, distinguish stopped rows from failures, omit cancellation summaries, preserve completed results, and exit nonzero without starting later phases.
- [x] Render list, bucket list and known buckets with rounded terminal tables and uncolored ASCII tables with headers when redirected. Show discovered manifest counts for buckets; preserve natural redirected widths, Unicode values and empty-result behavior.
- [x] Ignore build output and scratch/staging files.
- [x] Initial Conventional Commit.
- [x] Remove unused CLI error variants and pass workspace-wide strict Clippy.
- [x] Verify locked workspace tests on an older Rust 1.90.0 toolchain for x86_64-pc-windows-msvc.
- [x] Add Windows CI for nightly formatting, stable Clippy, Nextest, doctests and offline bootstrap checks.
- [x] Replace the LICENSE year/name placeholders with owner-supplied details.

## Manifest parsing and inspection

- [x] Load explicitly named JSON bytes and local files.
- [x] Derive names from file stems and retain read-error paths.
- [x] Enforce the 1 MiB input-size limit.
- [x] Retain original JSON values, without promising original formatting/key order.
- [x] Expose typed source data through `manifest()`.
- [x] Model all 31 named root fields in the referenced Scoop schema.
- [x] Model known architecture, installer, license, module, update, and hash-source fields.
- [x] Normalize scalar/list fields while preserving their ordering.
- [x] Parse binary aliases/arguments and persistence source/target tuples.
- [x] Preserve literal script lines, including blank lines, and update templates.
- [x] Detect lifecycle, installer/uninstaller, and checkver script locations.
- [x] Resolve architecture overrides per property for inspection.
- [x] Replace whole object properties rather than merging object members.
- [x] Distinguish 32bit, 64bit, and arm64 in the core model.
- [x] Preserve and report unknown extension paths, including nested update objects.
- [x] Parse SourceForge string/object alternatives.
- [x] Parse autoupdate hash objects/lists and separate `jp`/`jsonpath` keys.
- [x] Emit deterministic inspection schema version 2.

### Field coverage versus runtime work

Every field below has a source representation. The final column remains future
work. it is not implied by the parsing checkboxes above.

| Fields | Current representation | Runtime work remaining |
| --- | --- | --- |
| `version`, `description`, `homepage`, `license` | Typed metadata and bounded update comparison. normalized report | Broader source selection, homepage action |
| `$schema`, `##`, `_comment` | Typed source data | No execution expected. optional editing/validation tools |
| `cookie` | String-valued source map and shared RFC 6265 unquoted/quoted cookie-pair request headers | Non-string cookie values remain rejected by design |
| `url`, `hash` | Parsed sources (including Windows-safe Unicode filenames with ordinal collision checks), digests, bounded transfers and checked-only caching | Broader sources and CLI transfer execution |
| `architecture` | Typed branches and inspection fallback | Host detection, explicit selection, emulation/fallback policy |
| `depends`, `suggest` | Install/update closure execution, installed source/architecture reuse and removal protection. Suggestions aggregate after successful installation | Hold reconciliation, implicit helpers |
| `bin` | Owned native, batch and PowerShell aliases, fixed arguments and external references | Broader compatibility coverage |
| `persist` | File hard links, directory junctions, saved-data precedence, updates and uninstall/purge, Scoop-shaped `persist_data` effective-recipe requests, and owned `unlink_persist_data` uninstall acknowledgments | Reset; broader upstream compatibility |
| `env_add_path`, `env_set` | User and machine env_set expansion, individually owned PATH entries and conditional registry undo | None beyond broader compatibility fixtures |
| `extract_dir`, `extract_to`, `innosetup` | Native ZIP/ZIP64, tar/streams, 7z, CAB, MSI, Inno and NSIS LZMA staging with archive-indexed slots | Unsupported native variants and external fallback remain explicit boundaries |
| `installer`, `uninstaller` | File-before-script execution, substitutions, keep, native supervision and retained PowerShell scope | Broader compatibility fixtures |
| `pre_install`, `post_install`, `pre_uninstall`, `post_uninstall` | Ordered execution with native integrations, stored context and interruption recovery | Native helper dispatch and broader compatibility coverage |
| `shortcuts`, `psmodule` | CLI user and global destinations, owned shell-link files and module junctions, per-package PSModulePath entries | None beyond broader compatibility fixtures |
| `notes` | Ordered literal text and installation-time PowerShell expansion through captured output | Broader compatibility fixtures |
| `checkver`, `autoupdate` | Typed rules/templates | Release discovery, extraction, evaluation, recipe generation |

### Remaining schema/conformance decisions

- [x] Check in the pinned upstream schema and automate comparisons to it. current coverage uses `fixtures/scoop/schema.json` with provenance and parity assertions in `schema_fields`.
- [x] Separate tolerant reading from strict schema validation and document when each applies.
- [x] Validate version strings against the supported schema/runtime naming rules. do not assume SemVer.
- [x] Validate URI forms, accepted schemes, and template restrictions by context.
- [x] Parse effective expected digest algorithms and validate encoding/length during planning.
- [x] Enforce hash-extraction `mode` and `type` restrictions where appropriate.
- [x] Define support for .NET regex, JSONPath, and XPath validation/evaluation.
- [x] Audit array minimum lengths, uniqueness, and explicit empty-list behavior.
- [x] Audit optional `null` values versus absent properties.
- [x] Implement or explicitly document the uninstaller `file`/`script` oneOf rule.
- [x] Audit allowed fields in root, architecture, update, and installer contexts.
- [x] Keep extension preservation distinct from strict additionalProperties rejection.
- [x] Resolve arbitrary object values versus string-only cookie/environment maps.
- [x] Reconcile binary/persist tuple limits with schema and actual Scoop behavior.
- [x] Add upstream examples and schema-invalid cases beyond synthetic fixtures.

## Configuration and storage

- [x] Define the selected root and CLI precedence: `--root`, `DOKAN_ROOT`, `%LOCALAPPDATA%\dokan`, then `%USERPROFILE%\.dokan`.
- [x] Read and atomically replace validated root configuration for bucket refresh and download concurrency and segment limits. Preserve unknown fields during edits.
- [x] Use apps/buckets/shims/persist/state/cache/temp at the selected root, with shared top-level constants and owner-specific children.
- [ ] Handle Windows path normalization, long paths, case collisions, and invalid components.
- [x] Define installed-package records, owned namespaces, schema versions, and journaled state.
- [ ] Decide file metadata versus SQLite for authoritative state. keep rebuildable indexes separate.
- [x] Provide shared/exclusive cache leases and bounded cache-partial recovery.
- [x] Define installation operation/writer leases and activation/removal journal locations.
- [x] Keep source APIs and help/version handling explicit without selecting global core configuration.

## Sources and dependency resolution

- [x] Define validated package identities and bare/qualified request parsing.
- [x] Load explicit local manifest paths and explicitly registered local buckets.
- [x] Support modern/legacy/nested buckets with flat precedence, ambiguity errors and per-operation graph discovery caches.
- [x] Use registration order for bare requests and explicit buckets for qualified requests.
- [ ] Add optional ambiguity reporting beyond the current first-match lookup policy.
- [x] Return source paths and structured errors for malformed/missing packages.
- [x] Resolve `depends` into a stable dependency-first graph.
- [x] Deduplicate shared dependencies and detect cycles and conflicting sources.
- [x] Bound package/edge counts and use iterative graph traversal.
- [ ] Infer required extraction/helper dependencies where compatibility requires them.
- [x] Reuse installed unversioned dependencies with matching source/architecture, retained dependency edges and generation revalidation. Keep explicit already-installed requests as errors.
- [x] Reconcile full update closures from fresh changed recipes and retained unchanged edges, preserving sources/architectures and deduplicating shared dependencies.
- [ ] Extend installed-state reconciliation to holds.
- [x] Support bounded HTTP(S) manifest URLs and `download`/`install APP@VERSION` from registered Git bucket history (with bounded progressive deepening for shallow HTTPS buckets). Local-bucket history remains unsupported.
- [x] Add core Git bucket add/update/remove and revision tracking for public HTTPS/local sources, with dirty/history checks and transfer/tree limits.
- [x] Persist ordered core bucket registrations with atomic replacement and process writer leases. external local-directory removal preserves source files.
- [x] Persist Git committer timestamps alongside bucket revisions and display Updated dates, retaining unknown dates for local and older records.
- [x] Wire bucket lifecycle commands and explicit/environment/default root precedence.
- [x] Stage new bucket clones and registry writes under root/temp/buckets.
- [x] Cancel bucket add through explicit tokens and CLI Ctrl+C, awaiting the blocking worker before returning.
- [x] Observe and cancel bucket refresh through fetch/tree validation, finishing bounded checkout/head/registry publication once started. Preserve failed registration availability explicitly.
- [x] Refresh buckets with configurable bounded core workers under one writer lease and serialized registry publication. Default to four workers across CLI refresh paths, retain ordered results and unavailable sources, index sequentially and join active work on cancellation.
- [x] Scan the working tree after transfer instead of before it, so concurrent refresh workers reach the network together, and report ignored directories without recursing into them while retaining untracked, edited and local-commit protection.
- [x] Refresh managed buckets in place through git2, removing refresh copies, content fingerprints and checkout journals. Preserve bounded workers, Git checks and repairable registry metadata.
- [x] Recover abandoned unpublished clone/registry work under the writer lease with bounded containment checks.
- [x] Publish installation metadata from temp/install and recover abandoned metadata files only under both installation leases.
- [x] Test abrupt exits during transfer/checkout/validation, cancellation, reader/busy-writer behavior and temporary-path junctions.
- [x] Recover interrupted bucket publication/removal and stale registry revisions for add/remove through registry-committed journals and retryable rollback/cleanup.
- [x] Test abrupt exits during bucket publication, registry commit, rollback and cleanup, preserving foreign edits and allowing unrelated work during locked committed cleanup.
- [x] Request depth-1 HTTPS clones, keep local clones full-depth and preserve incremental refresh/history checks.
- [x] Validate shallow multi-commit/no-op refresh and preservation of dirty/local/rewritten history with an isolated smart HTTP fixture.
- [ ] Benchmark HTTPS clone transfer/time and test live proxy/TLS compatibility under the shallow policy.
- [x] Search metadata with bounded Rust regex, avoiding installation validation and repeated field decoding.
- [x] Rank search results by exact package name, other package-name matches, qualified name, then binary/alias, preserving bucket and package order within each tier.
- [x] Color known bucket names distinctly in terminal search and bucket tables, using one generic color for custom buckets.
- [x] Persist flat CRC-checked postcard search rows, reconcile Git/local edits and publish rows/revision atomically.
- [x] Recover corrupt/incompatible caches or fall back to fresh metadata, preserving diagnostics and incomplete-result errors.
- [x] Bound source reads across indexing/fallback. keep database, row and aggregate byte limits distinct.
- [x] Test cold/warm parity, locked-source hits, outdated-schema rebuilds, changed/deleted/renamed paths, corruption, limits and junctions.
- [x] Wire cached CLI search and refresh/cleanup of derived metadata after bucket changes.
- [x] Share source sync and index maintenance across all update forms. Reuse a clean, error-free managed Git index when its revision is unchanged; reconcile changed, missing, malformed and local indexes normally. Observe actual cache work and expose a conditional indexing phase.
- [x] Match the canonical manifest directory for both modern and legacy Git buckets when skipping unchanged inventory scans.
- [x] Restore persistent cached search after the direct-scan experiment, preserving CLI styling. Add inventory/index timings and an opt-in release comparison.
- [x] Add cache disk quota/age policy and corrupt-database quarantine cleanup.

- [x] Maintain search indexes without materializing package matches, retaining diagnostics, validation and fallback.

- [x] Retain owned verified artifact handles through publication and staging, move same-filesystem downloads into cache and verify cross-filesystem fallback copies. Preserve independent public API verification.

- [x] Share uninstall dependency inventory and operation lease across batches, remove selected dependents first, preserve per-request diagnostics and refresh admission after hooks or uncertain failures.

## Internal operation planning

- [x] Build partial typed previews from resolved local sources, dependencies, and explicit architecture.
- [x] Produce bounded install/reuse/failed/blocked dependency actions with per-request outcomes and isolated root failures.
- [x] Pair URLs with verification requirements. reject supplied hash-count mismatches when checking ordinary versions.
- [x] Decode MD5/SHA-1/SHA-256/SHA-512 hashes with field/index/package error context.
- [x] Keep extraction settings indexed by extracted archive, including empty placeholders. classification is deferred.
- [x] Resolve HTTP(S) basenames and #/ renames with ASCII Windows-name checks and per-package collisions.
- [ ] Extend filename/source support and enforce filesystem containment/no-overwrite behavior during staging.
- [ ] Define host architecture detection and explicit/emulated fallback behavior.
- [x] Report required hooks, installers, and integration capabilities for the selected recipe.
- [ ] Produce concrete integration actions and check available execution capabilities.
- [ ] Reject unsupported required behavior before mutating package state.
- [x] Capture installed dependency identities/generations and revalidate them under the operation lease before hooks and activation.
- [x] Capture immutable source revisions beyond retained recipes and bucket identities.
- [x] Keep planning an engine API. do not add a `plan` CLI command.

## Downloads and integrity

- [x] Reuse an HTTP client with explicit native TLS, timeouts, HTTP/2 support, and proxy policy.
- [x] Stream response bytes with bounded file/request/hostname concurrency and body-byte budgets.
- [x] Share global and per-host request limits across full-file transfers and byte ranges.
- [x] Split eligible artifacts larger than 10 MiB into up to 16 ranges (default 5) and show each range in the terminal gauge.
- [x] Allow ten active requests globally and at most five ranges per artifact by default, with validated config overrides.
- [ ] Benchmark segmented downloads to measure time to a verified file on Windows.
- [x] Handle manual redirects, explicit request headers, system/disabled proxies, and token cancellation.
- [x] Map validated manifest cookies into explicit request headers, retain same-origin redirects and drop them across origins without a cookie jar.
- [ ] Map remaining CLI/config inputs such as proxy and user-agent settings into request headers and transfer options.
- [x] Validate selected HTTP(S) URLs and ASCII download names during planning.
- [x] Validate redirect schemes/credentials/downgrades and keep the original planned filename.
- [x] Write only unique temporary files in an existing caller-owned directory. reject unsolicited ranges/encodings.
- [x] Define private cache-root checks, no-overwrite publication and bounded partial recovery. reject existing links/reparse points.
- [ ] Harden filesystem operations against hostile concurrent ancestor replacement if shared/untrusted roots become supported.
- [x] Provide bounded chunk/reader APIs for MD5, SHA-1, SHA-256, and SHA-512 verification.
- [x] Integrate streaming verification with HTTP completion checks and successful file writes/close.
- [x] Collect per-artifact results and continue independent requests after failures.
- [x] Gate installation on each requested root's complete dependency readiness, preserving independent closures and checked cache work.
- [x] Define core planning policy for absent hashes, nightly recipes, and explicit skips with distinct unverified reasons.
- [x] Record core portable-install unverified reasons.
- [x] Map CLI skip-hash policy and report explicit unverified reasons.
- [x] Write partial downloads privately, attempt cleanup after orderly failure/cancellation, and return completed file ownership.
- [x] Publish completed checked cache entries after revalidation and file sync, retaining the original download on cache errors.
- [x] Identify cache entries by typed algorithm/digest and reverify hits using the same returned read-only handle.
- [x] Implement core use/refresh/bypass modes, explicit entry eviction, and bounded interrupted-publication cleanup.
- [x] Attribute checked cache blobs to app/version references. List entries and remove app references without evicting blobs still shared by other packages.
- [x] Check the reopened file identity after cache moves, enforce index count limits on writes and skip unchanged ownership writes.
- [x] Bypass unverified artifacts rather than treating nightly/missing/skipped downloads as checked cache hits.
- [x] Honor core portable-install cache bypass without constructing ArtifactCache.
- [x] Map CLI no-cache to cache bypass.
- [x] Apply update force, cache bypass and hash-skip policy across the selected dependency closure.
- [ ] Define unverified-cache freshness/provenance if persistent reuse is added.
- [x] Add total cache quota and age eviction policies.
- [x] Recover claimed portable-install download/staging workspaces after abrupt process termination, with independent leases protecting live work.
- [ ] Define orphan ownership/recovery for standalone downloader/staging callers, which still supply their own temporary roots.
- [x] Define retry/resume rules that cannot silently trust corrupt partial data.
- [x] Test timeout, truncation, digest mismatch, byte limits, redirects, cancellation, and independent completion on loopback.
- [x] Test cache corruption, concurrent publication, Windows junction rejection, cross-process leases and abrupt-exit partial recovery offline.
- [ ] Test controlled HTTPS/proxy/HTTP2 behavior, disk-full/writeback failures, and broader crash boundaries offline.

## Extraction and staging

- [x] Share archive layout admission and bounded output primitives independently of backend decoding.
- [x] Stage TAR and gzip/bzip2/xz/zstd streams natively with bounded decoded temporary data, raw TAR metadata admission and checksum completion.

- [x] Implement blocking classic ZIP Stored/Deflate and plain-file staging into owned temporary directories.
- [x] Support bounded single-disk ZIP64 metadata and Unicode paths with Windows ordinal case-collision checks.
- [x] Classify extended ZIP-family suffixes (`.msix`, `.vsix`, `.appx`, bundles) and explicitly reject recognized unsupported archive/multipart formats and encrypted ZIP entries without falling back to plain files.
- [ ] Support encrypted archives, multipart sets (`.001`), non-PE SFX, RAR and other NSIS compression methods.
- [x] Apply extract_dir/extract_to in archive order, including blank slots. plain files consume no slot.
- [x] Reject traversal, absolute/drive/UNC paths, alternate streams, device names, ZIP special files and existing reparse-point roots within the private-root contract.
- [x] Match Windows `Expand-Archive` for Unix ZIP symlinks in `Expand-ZipArchive` by writing target bytes as ordinary files. Direct staging and `Expand-7zipArchive` still reject ZIP symlinks.
- [x] Reject file/directory and case collisions, missing wrappers and duplicate archive names before creating a stage. Compare repeated Burn destinations during staging and never overwrite files.
- [x] Bound input/expanded bytes, classic ZIP directory allocation, entry/node counts, path bytes and depth across a package.
- [x] Classify compound TAR suffixes and compressed streams explicitly without treating recognized unsupported archives as plain files.
- [x] Stage native 7z solid/independent blocks, encoded headers and bounded Windows PE 7z SFX overlays using the unmodified upstream decoder, with path/count/output checks and checksum completion.
- [x] Stage absolute-offset ZIP overlays and WinZip sections via the 7-Zip route without executing PE stubs.
- [x] Extract PE `CABINET` resources through the bounded CAB decoder for PortQry.
- [x] Extract CRC-protected solid and non-solid NSIS LZMA payloads from renamed PE32 and PE32+ installers. Verify Elm, GnuPG 1, 7+ Taskbar Tweaker and foobar2000.
- [x] Verify deflated empty ZIP directories before admitting them. Keep rejecting nonempty or corrupt directory streams.
- [x] Decode ZIP Deflate64, BZip2, LZMA and PPMd with independent fixtures and preflight variable decoder memory.
- [x] Decode `.lzma` and `.tar.lzma` with dictionary and decoded-byte limits for MSYS recipes including `coreutils`.
- [x] Restrict ZIP detection to ZIP and 7-Zip helpers. Reject ZIP input to installer helpers before staging or source removal.
- [x] Cover standalone compressed streams in `Expand-7zipArchive` alongside compound TAR archives.
- [x] Extract native CAB and MSI source trees without executing installer actions. Strip the MSI `SourceDir` root and resolve `extract_dir` within it. Restrict external/loose media to declared, policy-verified handles and reject missing members.
- [x] Extract embedded Inno user files through native checksum-verifying streams with `{app}` and explicit constant-directory selection. Exercise shared locations, unsafe paths, saved-cache installation and explicit unsupported slices.
- [x] Decode embedded BZip2 Inno payloads in native staging and `Expand-InnoArchive`. Verify the x64 OpenSSL Light and LTS Light extraction recipes.
- [x] Number distinct payloads at identical authored Inno paths in entry order (`file,1.ext`, `file,2.ext`). Collapse matching shared-location repeats after checksum verification. Reject aliases and generated-name collisions without overwriting files or evaluating installer conditions.
- [ ] Replace the temporary `inno` Git pin with a crates.io release containing upstream PR #226.
- [ ] Expand Burn compatibility beyond contiguous v2 UX/optional attached CABs. Certificate framing is structural only, not Authenticode or publisher verification. Split and non-v2 variants remain unsupported; external payloads are intentionally omitted without probing.
- [x] Reuse a Burn destination only when separate cabinet members decode to identical bytes. Python installers can list duplicate names for per-user and all-users variants.
- [x] Expose synchronous cache/staging APIs for caller-bounded blocking workers. never spawn extraction on network pollers implicitly.
- [x] Attempt owned TempDir cleanup on errors, token cancellation and owner drop. preserve input/cache/active installation paths.
- [x] Return distinct typed Inno staging diagnostics for external slices, split/encrypted/reparse members while preserving upstream Inno errors.

## Installation state, updates, and recovery

- [x] Install a first supported portable package into an isolated dokan root.
- [x] Write installed manifest/source/version/architecture records atomically.
- [x] Record installation completion timestamps before commit intent, preserve them through recovery/reuse and display Updated dates from stored metadata.
- [x] Keep one installed manifest with validated hook changes and a single record fingerprint.
- [x] Create and verify Windows current junctions over stable nonce-named generations.
- [x] Journal activation and destructive operations before mutation.
- [x] Scope activation, update and removal recovery journals per package; retry independent operations and preserve pending-package dependency protection.
- [x] Report interrupted uninstall cleanup clearly and treat a successful journal retry as completed removal.
- [x] Use a short activation lock. download/extract outside that lock.
- [x] Recover after process termination at each mutation boundary.
- [x] Implement core journaled portable removal and installed listing/lookup.
- [x] Wire portable install/uninstall/list/prefix CLI callers through `InstallStore`.
- [x] Identify installation state from its explicit validated layout without a root marker file.
- [x] Share the selected root with apps/buckets/shims/persist, authoritative state, reusable cache and disposable temp namespaces.
- [x] Test root-level apps/shims paths and preservation of occupied namespaces/sibling data.
- [x] Implement named/all portable updates with structured per-request and unique package outcomes, 1,024-package/16,384-edge graph limits and shared transfer budgets.
- [x] Make bare `update` refresh sources and list newer installed-package versions without executing package operations.
- [x] Report each failed source once, skip its apps during bare `update`, and report an incomplete check while still listing updates from available sources.
- [x] Compare supported opaque version spellings against pinned Scoop fixtures. Skip equivalent/older sources, force equal-version roots without downgrades, and always refetch nightly packages.
- [x] Journal old/new lifecycle boundaries and ownership-checked native replacement, with pre-commit rollback, post-commit completion and no script replay.
- [x] Retain one previous generation, temporarily copy old non-persistent files only for removal hooks, and separate retryable retirement intent from active replacement intent.
- [x] Preserve saved data, unknown active metadata, resolved dependency ownership and original environment undo values through successive updates.
- [x] Implement explicit cleanup of inactive generations with durable retirement intent, preserving the active generation and saved data.
- [x] Add journaled `reset APP` to restore owned integrations from the active generation without replaying recipe hooks.
- [x] Implement exact selection of a retained local generation through `reset APP@VERSION`, restoring owned integrations without replaying hooks.
- [x] Implement downloading and installing versions that are not locally retained.
- [x] Persist installed-package holds, exclude held packages from named/all/forced updates, retain held dependencies, and preserve Scoopfile markers. Global holds require an elevated terminal. Self-update holds remain unsupported.
- [x] Reuse held update nodes by installed identity and count them against the same package limit as other nodes.
- [x] Restore Scoopfile holds on matching existing and newly installed packages without warning that holds are unsupported.
- [x] Define global installation/elevation boundaries without silently changing user roots. Global installs use `%ProgramData%\dokan` (overridable via `DOKAN_GLOBAL_ROOT`), require an already-elevated process, keep their own cache, and verify a protected root DACL.
- [x] Retain unknown installed-record fields and reject unsupported schema versions.
- [x] Persist validated direct dependency identities with default-empty compatibility for old dependency-free records. Protect both uninstall paths before scripts, deletion and purge.
- [x] Reject hook dependency mutations and retain dependency ownership through abrupt-exit activation recovery.
- [ ] Design installed-state migrations after release when compatibility is needed.
- [x] Recover claimed orphan preparations and operation workspaces without committed intent, after journal settlement and without sweeping active/retained generations or saved data. Preserve unclaimed legacy work.
- [x] Test live cross-process workspace leases, repeated exits during claim/cleanup, partial deletion, locked files, corrupt ownership and reparse rejection offline.
- [ ] Provide power-loss durability guarantees beyond the existing file-content sync and atomic metadata replacement boundaries.

## Application integration and script compatibility

- [x] Pin remaining installation selection/order, argument substitution, script-wrapper and independent-mode contracts with inert upstream integrations. These reference fixtures do not imply dokan runtime support.

- [x] Record the PowerShell subprocess architecture and process-wrap dependency choice in [docs/powershell.md](docs/powershell.md).
- [x] Implement the bounded Tokio/process-wrap subprocess runner with explicit commands and managed-job cleanup.
- [x] Launch explicitly selected powershell.exe/pwsh.exe for caller-owned .ps1 files with fixed engine flags and literal arguments.
- [x] Run controlled file-invocation compatibility tests against Windows PowerShell 5.1 and PowerShell 7.
- [x] Test process arguments/environment, closed stdin, dual-stream bounds, exit failures, timeout, cancellation and worker/descendant cleanup with synthetic fixtures.
- [x] Expose bounded live helper-message/error events with phase/request IDs and explicit drop/byte counters.
- [x] Preserve typed terminal PowerShell error metadata independently of the display queue.
- [x] Preserve Scoop helper console output and information-stream behavior alongside structured metadata.
- [x] Test abort console output and exit codes when the metadata queue is full.
- [x] Bound diagnostic text and test Unicode truncation, queue overflow, malformed frames and early error preservation.
- [x] Preserve UTF-16 surrogate pairs when truncating expanded notes and captured hook output at line and session limits.
- [ ] Expose live raw stdout/stderr events alongside the existing final captures.
- [x] Implement the private control pipe, bridge handshake and bounded context/manifest exchange.
- [x] Reuse one PowerShell process across explicit hook phases with cancellation, timeout and failed-session handling.
- [x] Service typed correlated helper calls during active hooks, sharing phase deadlines and bounded cancellation cleanup. Expose an explicit dispatcher and managed process helper with literal/list arguments and accepted exit-code policy.
- [x] Preserve empty hook arrays so Scoop's truthiness fallback remains available during execution.
- [x] Add stable generation paths and journaled current-link publication/removal.
- [x] Add an operation lease and pre-install phase recovery without script replay.
- [x] Build separate native EXE/COM shims with aliases, fixed arguments and raw argument forwarding.
- [x] Install extensionless package `bin` scripts with an exact `#!/usr/bin/env python3` or `#!/usr/bin/python3` first line without requiring Python. Resolve the interpreter on the caller's `PATH` at launch.
- [x] Use GUI launchers for native aliases targeting Windows GUI executables, including custom, environment and post-install aliases. Existing shims pick up the change when regenerated by a package update or by removing and recreating a custom shim.
- [x] Preserve valid Windows shim stdio and redirect stale standard handles to NUL.
- [x] Limit native shim handle inheritance to the target's standard streams so detached descendants that redirect output do not keep extra pipe writers open.
- [x] Forward hidden-window requests and keep detached console shims from opening a console when starting their targets.
- [x] Cap the packaged Windows shim at 8 KiB (8192 bytes) with a bounded launch-only UTF-16 sidecar.
- [x] Track native command ownership, reject foreign conflicts and remove only matching command files.
- [x] Test abrupt exits, partial shim pairs, changed command files and redirected current links.
- [x] Exercise bucket ZIP install, two native aliases, conflicts, uninstall and offline cache reinstall through the CLI.
- [x] Add owned batch and PowerShell command wrappers with pipeline forwarding, literal fixed arguments, exit codes and `$persist_dir` substitution.
- [x] Resolve payload, absolute external and caller PATH/PATHEXT targets without adopting external files. Verify wrapper ownership through update and uninstall.
- [x] Reject incompatible schema-3 installed records without removing data. Schema 4 records wrapper fingerprints and external references.
- [x] Add read-only shim listing/details and custom EXE/COM/BAT/CMD/PowerShell aliases with owned, recoverable add/removal.
- [x] Let a newly installed package take over an installed package's aliases while retaining the previous provider.
- [x] Add journaled `shim alter NAME` with a numbered choice or explicit `--provider APP`, expose package alternatives in shim details and restore an alternative when the selected provider is removed.
- [x] Preserve provider selection through package updates and alias changes, and recover interrupted provider transitions.
- [x] Implement persistent file/directory mappings, saved-data precedence, backups and uninstall/purge.
- [x] Support lifecycle `persist_permission` as a scope-matched hook validation, leaving user-scope permissions unchanged and adding an idempotent inheritable Users modify ACE on global `persist/<app>` directories.
- [x] Expand user env_set in PowerShell scope and apply/remove registry values with conditional ownership undo.
- [x] Apply/remove user recipe PATH entries with individual ownership, preserving preexisting paths, other packages and later edits.
- [x] Keep `env_add_path` directories PATH-only (no automatic shimming) and prune legacy auto-generated `env_add_path` shims during `dokan reset` while migrating owned `PATH` entries.
- [x] Provide an opt-in PowerShell `Refresh-DokanEnvironment` helper for importing persisted environment changes into the calling shell while retaining session-only variables and process-only PATH entries.
- [x] Add the selected root's shims directory to user PATH after successful interactive installs, preserving existing values and broadcasting the Windows environment-change notification. Keep the root entry after package uninstall so other commands remain available; noninteractive installs leave the registry unchanged.
- [x] Store Dokan-managed `bin`, `shims`, and recipe `env_add_path` entries exclusively in `DOKAN_PATH` (user) and `DOKAN_GLOBAL_PATH` (global), referencing `%DOKAN_PATH%` / `%DOKAN_GLOBAL_PATH%` from `REG_EXPAND_SZ` `PATH` and migrating legacy direct `PATH` entries on `dokan reset`.
- [x] Add global environment integration targeting `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment` via explicit `EnvironmentTarget` scope.
- [x] Create/remove owned shortcut files in an explicit Start Menu directory and module junctions in an explicit module directory, with per-package PSModulePath ownership.
- [x] Capture expanded notes after post-install in the retained PowerShell scope for both installation and update.
- [x] Test common integrations through replacement, late-hook rollback, field removal, foreign edits, pre-download conflicts and abrupt-exit install recovery.
- [x] Apply CLI user shortcut/module destination selection, lazy directory creation and updated help. See [common recipe integrations](docs/common-recipe-integrations.md).
- [x] Implement and test the documented Scoop variable, scope and basic helper subset against pinned upstream functions, including dependency-version lookup and deferred PATH directories.
- [x] Implement bounded Scoop `ensure` directory creation within payload and persist roots.
- [x] Add Scoop's read-only `is_admin`, `friendly_path`, `installed`, and `currentdir` helpers. Installed checks use the validated hook snapshot; currentdir returns the explicit Dokan current path without probing directory existence.
- [x] Add read-only `Get-EnvVar` matched to the active operation scope. Lifecycle reads use the explicit Rust `EnvironmentTarget` (defaulting to `HKCU\Environment` for user operations), preserve raw `REG_SZ`/`REG_EXPAND_SZ` text, and return missing values as null. Standalone sessions retain PowerShell's current-user fallback.
- [x] Queue user-scope `Set-EnvVar` post-install writes for journaled publication and removal.
- [x] Add Scoop's `Get-AbsolutePath` helper and `fullpath` compatibility alias.
- [x] Add Scoop's `Get-RelativePath` and `is_in_dir` path helpers.
- [x] Add read-only `Get-CommandPath` and `Split-PathLikeEnvVar` helpers, tested with both local PowerShell engines.
- [x] Add read-only `Get-AppFilePath` and `file_path` for literal existing files beneath installed current payloads, with snapshot-only lookup and path/reparse containment.
- [x] Add lifecycle-only read-only `Find-BucketDirectory` for locally available registered checkouts. Default resolves modern manifest directories/legacy roots; `-Root` returns the canonical checkout root. Unknown/unavailable names return null; verified per-generation snapshots are retained for uninstall and old-package update hooks.
- [x] Add read-only `Get-HelperPath` for installed helper snapshots, upstream fallbacks, PATH-only Git fallback, and per-request pipeline processing.
- [x] Add read-only `shortcut_folder` lookup, queued `startmenu_shortcut` for post-install hooks, and validated `rm_startmenu_shortcuts` uninstall acknowledgments matching the active user or global scope with candidate-scoped targets/icons and journaled ownership. Reject mismatched or unavailable destinations without creating directories.
- [x] Add queued `shim` for post-install EXE, COM, BAT, CMD, and PS1 targets in the candidate payload, matching the active user or global scope with journaled alias and script-wrapper ownership.
- [x] Add Scoop utility and UTF-8 helpers (`fname`, `strip_ext`, `strip_filename`, `strip_fragment`, `sanitary_path`, `is_directory`, `Test-CommandAvailable`, `Test-GitAvailable`, `Test-HelperInstalled`, `debug`, `run`, `Get-DefaultArchitecture`, `Format-ArchitectureString`, `Out-UTF8File`).
- [x] Validate lifecycle `rm_shim` requests against the installed owner, recorded alias, explicit Dokan shim root, and Rust-supplied uninstall/update hook phase; leave removal and provider promotion to the journaled native boundary.
- [x] Validate lifecycle `unlink_persist_data` requests against the recorded package mappings, old physical payload, and Rust-supplied uninstall/update hook phase; leave unlinking to the existing journaled native boundary.
- [x] Add bounded payload-scoped `Expand-7zipArchive`, `Expand-ZipArchive`, `Expand-MsiArchive`, and `Expand-InnoArchive` for install and installer hooks, with content-detected ZIP-family/native CAB and suffix-classified TAR support in `Expand-7zipArchive`, plus embedded MSI/Inno payloads. Inno selectors follow Scoop's `{app}` default, relative-under-`{app}`, and literal constant behavior. Leading `{code:Identifier}` member roots map to literal `{code_Identifier}` paths without evaluation. Unsupported switches, MSI external media, and unsupported Inno slices/members are explicitly rejected.
- [x] Support Scoop `movedir` within the provisional payload during `pre_install` and installer hooks, with full no-overwrite preflight, bounded merge/cancellation, and safe subdirectory-to-ancestor flattening. External/persist paths, reparse points, payload-root sources, and other overlapping paths are rejected.
- [x] Add Scoop `ConvertToPrettyJson` and manifest value normalization for recipe pipelines, preserving JSON escapes safely and testing nested values on both PowerShell engines.
- [x] Add literal 7z archive subtree selection (`-ExtractDir`) with flattened output and pre-mutation validation, plus opt-in removal of the exact source after successful merge.
- [x] Journal user PATH changes from supported Scoop `Add-Path` and `Remove-Path` hooks; broader mutating helpers remain unsupported.
- [x] Execute pre_install after extraction and validate effective changes before native integrations.
- [x] Connect all six script hook phases with Scoop ordering and one session per operation.
- [x] Run script-only installers before native publication and post-install after native integrations.
- [x] Uninstall from the retained installed recipe with pre/uninstaller hooks before removal and post-uninstall before purge.
- [x] Journal reversible install integrations, removal script boundaries and post-uninstall without automatic script replay.
- [x] Test all hook phases, architecture fallback, retained scope, failure, cancellation, native rollback and abrupt exits on both PowerShell engines.
- [x] Execute installer/uninstaller files before scripts with scalar/list substitutions, keep and managed native exit handling. Retain PowerShell files in the session and journal execution without recovery replay.
- [x] Expand supported template variables at the correct phase.
- [x] Document recovery limits for hooks that alter external state.
- [x] Retain required bucket execution assets and record source identity for uninstall. `Find-BucketDirectory` reads verified per-generation `bucket-assets/` snapshots during uninstall and old-package update hooks, and live registered checkouts during install.
- [x] Compare controlled context, hook selection, scope, mutation and output fixtures against pinned Scoop functions on both local PowerShell engines.
- [ ] Expand compatibility coverage to real installation/uninstall operations before claiming drop-in behavior.

## CLI compatibility and command execution

- [x] Keep Clap definitions as the parser/help source of truth.
- [x] Use typed architecture values and a separate core architecture type.
- [x] Keep operation planning internal. do not add a plan command.
- [x] Pin the everyday v0.1.0 command and flag forms to [Scoop f23697ec](https://github.com/ScoopInstaller/Scoop/tree/f23697ec060ddb91c72a3749aaff224fd86b84c6/libexec) in [parser tests](crates/dokan-cli/src/scoop_contract.rs). Accept case-insensitive architecture aliases for install, download and depends.
- [ ] Track differences outside the tested forms: `shim update` and known-bucket search on local misses. Keep self-update explicit and global cleanup scoped to the global root.
- [x] Register and implement bare read-only `cleanup` listing, named/all removal forms, optional stale-cache eviction, and elevated `--global` cleanup.
- [x] Report deferred generations, restores, update workspaces and admission limits in `checkup`, `checkup --json` and the `cleanup` table. Separate interrupted transactions from deferred cleanup and verify targeted retries after releasing locks.
- [x] Accept a standalone `*` for `cache show`, `cache rm`, `cleanup`, `reset` and `update`. Reject mixed wildcard and named targets.
- [x] Wire registered/local recipe info/cat with accurate help and a read-only,
  Scoop-style aligned info summary.
- [x] Describe native extraction, installer/uninstaller files, script/native shims, external references, global scope and user integrations accurately in CLI help. Keep unsupported dependency flags explicit.
- [x] Apply explicit `--powershell PATH` selection to install, update and uninstall without engine fallback. Test native and PowerShell installer files, script pipelines, batch/external wrappers and native Inno extraction through the CLI.
- [ ] Extend info/cat compatibility to remote-source behavior.
- [x] Support `config`, `config NAME [VALUE]` and `config rm NAME` with read-only default, effective, JSON and path views.
- [ ] Audit all short/long flags, nested actions, positionals, and architecture aliases/case handling.
- [x] Generate static PowerShell and Nushell completions from the shared Clap command tree with `dokan completions`.
- [ ] Define stable exit codes, progress/output behavior, no-color/noninteractive handling, and error context.
- [x] Test text/JSON broken-pipe classification without masking core read failures.
- [x] Test help/version, invalid arguments, pending operations and closed JSON output.
- [x] Test bucket/discovery and portable CLI workflows through the binary.
- [x] Exercise the v0.1.0 everyday workflow on Windows: search a local bucket, install, run a shim, update, filter installed apps, export settings and holds, import into a fresh root, run the restored shim and uninstall.

The table records runtime support, not just whether Clap recognizes a name.
Every unchecked runtime row needs implementation and command-level tests.

| Command | Current syntax | Runtime |
| --- | --- | --- |
| `help`, root help/version | Generated by Clap | Implemented |
| `alias` | Defined | Pending |
| `bucket` | Defined | Add/list/known/update/rm implemented for supported Git/local sources |
| `cache` | Defined | Show checked and unverified downloads; remove app references safely or clear all entries |
| `cat` | Defined | Registered/local manifests |
| `checkup` | Defined | Read-only local environment, NTFS, Long Paths, Defender (best-effort registry check), PowerShell, shim launcher, PATH, root layout, global ACL, recovery journal, bucket, search quarantine, and package integrity diagnostics (`--verbose`, `--json`) |
| `cleanup` | Defined | Remove inactive generations; `--cache` retains active-version references |
| `completions` | `powershell` or `nushell` | Print a static shell completion script |
| `config` | Defined | List, read, set and remove bucket refresh and download preferences |
| `create` | Defined | Interactive HTTP(S) manifest draft generation; rejects overwrite |
| `depends` | Defined | Resolve registered/local manifest dependencies transitively in install order. Current dependency fields are architecture-independent |
| `download` | Defined | Local, bucket, bounded HTTP(S), and bounded registered-Git-history sources (deepening shallow HTTPS buckets within 10,000 commits), checked and separately retained unverified downloads |
| `export` | Defined | Scoop-compatible JSON for registered buckets and installed apps, including held-package markers. `--config` includes saved bucket and download preferences |
| `hold` | Defined | Persist an installed-package update hold. `--global` requires an elevated terminal. Self-update holds are unsupported |
| `home` | Defined | Open the selected manifest's validated HTTP(S) homepage on Windows |
| `import` | Defined | Merge supported preferences, register buckets and import supported apps in bounded batches from a local or HTTP(S) Scoopfile. Resolve `<auto-generated>` entries through Git history. Remote app manifests remain unsupported. |
| `info` | Defined | Aligned text/JSON summaries for registered/local manifests, matching installed state, and verbose details |
| `install` | Defined | Explicit dependency graphs using supported ZIP, TAR/stream, 7z, CAB, MSI, Inno and plain-file staging, auto-adds the `main` bucket when empty, `--independent` to skip dependencies, historical `APP@VERSION` installs and non-retained replacement from Git bucket history, installed dependency reuse and owned command providers |
| `list` | Defined | Installed records, held-package status and case-insensitive regex matching on names |
| `prefix` | Defined | Verified current link to the stable package payload |
| `reset` | Defined | Reapply active integrations or select an exact locally retained generation without running hooks |
| `search` | Defined | Cached metadata search with text/JSON output |
| `shim` | Defined | List/info, `info -v` fixed arguments and launcher fingerprint, custom EXE/COM/BAT/CMD/PowerShell add/rm, journaled package-provider selection, and `--global` scope (reads need no elevation) |
| `status` | Defined | Installed app versions, held-package status, and managed bucket upstream status. Show outdated buckets as a normal result. `--local` skips remote checks |
| `unhold` | Defined | Remove an installed-package update hold. `--global` requires an elevated terminal. Self-update holds are unsupported |
| `uninstall` | Defined | Ordered removal hooks, journaled native cleanup and optional purge |
| `self-update` | Defined | Explicit bootstrap updates with `--check`, `--prerelease` and `--force` |
| `update` | Defined | Named/all/wildcard portable updates refresh managed buckets first, support `--independent` and skip held packages. Bare invocation refreshes buckets. |
| `virustotal` | Defined | Pending |
| `which` | Defined | Resolve installed shims and caller PATH commands |

- [ ] Wire core operations into each pending row without adding business logic to the CLI.
- [ ] Retain Scoop command/flag names without reproducing /?, --%, or case-insensitive command names.
- [x] Distinguish package update, bucket refresh and explicit Dokan self-update. Reject conflicting targets and unsupported flags before mutation.
- [x] Reuse package download and update rows, phase headings and timed summaries for self-update. Keep redirected output free of progress messages.
- [ ] Complete import/export edge-case compatibility; implement aliases and optional remote integrations.

## Release discovery and maintainer functionality

- [ ] Fetch and evaluate supported checkver sources and rules.
- [ ] Define PowerShell/.NET-specific matching compatibility before choosing evaluators.
- [ ] Evaluate autoupdate templates and hash extraction rules.
- [ ] Generate and validate candidate manifests without changing installed packages.
- [ ] Test source changes, missing versions, malformed feeds, and unsupported rules.

These follow a working package installation core. parsing the recipes is already
implemented, while release-discovery execution is not an installation prerequisite.

## Rust skills review

- [x] Review ownership, typed errors, enum state, async boundaries and deterministic tests against the supplied Rust skills.
- [x] Keep artifact cleanup ownership with cache/download inputs and move resolved recipes into the engine.
- [x] Remove repeated per-artifact plan construction during cache publication.
- [x] Pair verifier requirements with hash state in one enum.
- [ ] Measure representative release workloads before further hashing/transport optimization.

## Verification, performance, and release readiness

- [x] Manifest input/normalization/size/read-error regression tests.
- [x] Entry order, alias, argument, persistence, and invalid-shape regression tests.
- [x] Named schema-field fixture and nested extension-path tests.
- [x] Local manifest info text/JSON integration coverage through `info`.
- [x] Local repository, dependency graph, architecture planning, and capability regression tests.
- [x] Expected digest parsing, canonical serialization, and selected-architecture error regressions.
- [x] Download source/filename, rename, encoding, collision, and package-context regressions.
- [x] Verification-policy, nightly/skip precedence, source validation, and per-dependency version regressions.
- [x] Streaming vectors, chunk boundaries, mismatch, read failure, bypass, and size-limit regressions.
- [x] Workspace strict Clippy and formatting passed on 2026-10-26.
- [x] Concurrent transfer limits, fairness, redirects, local failures, retention, and temporary ownership regressions.
- [x] Most recent active validation: 533 workspace tests pass on Windows with Rust 1.99.1, plus the added locked-manifest batch regression, 2026-11-01. Formatting, strict Clippy and Rust 1.90.0 all-target checks pass. Includes owned artifacts, dependency-aware uninstall, cache maintenance, lifecycle and recovery coverage.
- [x] Apply CLI discovery/portable workflows and implement future CLI additions directly with tests and focused commits.
- [x] Apply dependency-aware installation to the active CLI with unique dependency rows, reuse reporting, accurate new-install counts and per-request failure status.
- [x] Test chains/diamonds, source conflicts, cycles, limits, retained dependency reuse, cancellation, offline caches, child PATH/environment, hook mutation rejection, removal protection and generation/crash recovery.
- [x] Keep update cancellation distinct from dependency failures, render interrupted fetches once, and preserve the shared bucket/package detail column.
- [ ] Extend parser tests with the pinned upstream contract and representative real recipes.
- [ ] Add fuzz/property tests at manifest, path, archive, and state boundaries where useful.
- [ ] Test Windows activation, locked files, permissions, links, and antivirus-related failures.
- [x] Add deterministic local HTTP integration tests without external network requests.
- [x] Add loopback transfer and download-to-cache-to-ZIP-stage regression tests.
- [ ] Add broader filesystem mutation/writeback failure injection.
- [ ] Establish cold/warm startup, parsing, lookup, transfer, extraction, and activation benchmarks.
- [ ] Record peak memory, dependency/build footprint, and representative Windows workloads.
- [ ] Measure concurrency defaults. do not infer speed from async use or enum layout alone.
- [x] Document installation, root selection, supported manifest boundaries, deferred migrations, and recovery in README.md and the linked architecture/recovery guides.
- [x] Add a bootstrap installer for `<root>/bin` with checksum verification, ownership marker, PATH, `-Force` and `-Uninstall`, plus offline installer tests.
- [x] Restrict installer cleanup to the current staging directory and roll back only completed executable moves. Retain backups when restoration fails.
- [x] Automate patch release PRs with Release Please and git-cliff. Validate merged commits, package both Windows x64 executables and publish an annotated tag, archive and `SHA256SUMS`.
- [x] Support numbered release candidates in release checks, Windows packaging, explicit installer upgrades and GitHub prerelease publication.
- [x] Increment release candidate numbers automatically while the manifest is a prerelease.
- [x] Add manual, scheduled and release PR workflows for advisory live Windows container tests.
- [x] Prepare releases after successful main CI, share version edit rules with PR validation, and reuse the exact base commit's tested binaries for PR smoke tests.
- [x] Reconcile pending merged release PRs against published assets and annotated tags before running Release Please.
- [ ] Configure release PR credentials and main branch protection. Verify the first automated publication and its downloaded archive on a clean Windows machine.
- [x] Keep `<root>/bin` outside cache/temp cleanup, package removal and recovery. The installer and self-update own those files, and no command resets the root.
- [x] Treat fresh roots as empty without initializing installation storage. Keep `list` and `status` usable before the first install and report missing apps by name.
- [x] Cover bootstrap files, bucket-only roots, global-only packages, first install and final uninstall in offline CLI tests.
- [x] Exercise local and global installs of 7-Zip, Git, ripgrep and Notepad++ in disposable Windows containers. Verify protected global root creation, user bucket assets in global hooks, shims, GUI startup and removal.
- [ ] Define independent signature verification for bootstrap and self-update.
- [x] Update the running bootstrap installation from official Windows x64 releases. Verify checksums, check the staged CLI version and recover journaled replacements offline.
- [ ] Publish only when explicitly requested. keep release limitations accurate.
