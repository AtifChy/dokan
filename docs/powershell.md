# PowerShell execution

Dokan runs recipe scripts in an explicitly selected Windows PowerShell 5.1 or
PowerShell 7 process. `dokan-core` owns process supervision and hook sessions;
the CLI selects the engine, supplies operation settings, and renders results.
This is a tested Scoop-compatible subset, not full Scoop compatibility.

[`TODO.md`](../TODO.md) is the source of truth for supported and unfinished
features. The [pinned Scoop fixtures](../crates/dokan-core/tests/fixtures/scoop/README.md)
record the upstream revision and the behavior covered by offline comparisons.

## Process and session boundaries

`run_process` supervises an explicit Windows executable using Tokio and
`process-wrap`. It closes stdin, drains stdout and stderr concurrently, retains
bounded output, and supports timeouts, cancellation, and Job Object cleanup.
`run_powershell` invokes a caller-owned `.ps1` file with fixed noninteractive
flags and literal arguments. Neither API discovers an engine or retries with a
different executable.

`PowerShellSession` keeps one process for the hook phases of a package operation.
It starts lazily when a recipe needs PowerShell and is not shared across
packages. Install, update, and removal each supply their own context, selected
engine, environment, paths, limits, runtime, and cancellation token. The core
does not print, prompt, configure logging, or choose global configuration.

The session uses a private local named pipe for control messages. Bounded,
versioned JSON frames carry phase requests, helper calls, completion, and errors.
Large manifest/context values travel through bounded files in an owned workspace.
The pipe is separate from stdin, stdout, and stderr, so recipe output is never
parsed as protocol data.

Windows PowerShell 5.1 and PowerShell 7 are tested against generated scripts and
pinned Scoop functions. The parent validates the worker handshake, phase
responses, and effective manifest snapshots. A timeout, cancellation, protocol
error, invalid snapshot, or failed phase poisons that session; it cannot report
success afterward. Normal shutdown waits for worker exit and output drains.

This process boundary is not a sandbox. Recipe scripts run with the user's
permissions and can have external effects that Dokan cannot undo.

## Hook lifecycle

One session is retained through the script phases for a package operation. Install
and removal execute the following phases in Scoop order:

| Operation | Order |
| --- | --- |
| Install | `pre_install`, installer file and script, native integrations, `post_install` |
| Update | Old removal hooks and integrations, then new install hooks and integrations |
| Uninstall | `pre_uninstall`, uninstaller file and script, native removal, `post_uninstall`, optional purge |

Installer and uninstaller files run before their manifest scripts. Native files
use the supervised process runner; PowerShell files run in the retained session.
Relative file paths must remain inside the package payload and cannot traverse
reparse points. Arguments use the supported Scoop substitutions. Native files
must exit successfully and are removed after success unless `keep` is set.

Hooks run against a stable package generation. The operation lease prevents
concurrent recovery while a script is running; short writer leases are used only
for state publication. Before commit, Dokan validates the effective recipe and
records owned native changes. Failed install work conditionally undoes those
changes while preserving saved data. Early uninstall failures keep the package.
A failed `post_uninstall` leaves the package removed and saved data intact, even
when purge was requested.

Recovery uses journaled intent and ownership records. It may finish or undo
recorded native changes, but it never reruns a recipe script. Arbitrary script
effects outside Dokan's recorded integrations cannot be rolled back. See
[process-crash recovery](recovery.md) for bucket and installation recovery
boundaries.

## Scoop context and helpers

The bridge supplies the supported recipe context, including `$app`, `$version`,
`$architecture`, `$global`, `$cmd`, `$manifest`, `$dir`, `$original_dir`,
`$persist_dir`, and `$bucketsdir`. The CLI supplies the selected user root's
`config.json` path and the resolved `bucket_update_interval`,
`bucket_update_workers`, `download_max_active_files`, and
`download_max_segments` values in `$scoopConfig`, including for global package
operations. Unknown JSON fields are excluded from that variable. Dokan does
not load the user's Scoop configuration.

Supported helpers include hook/installer invocation, substitutions, external
command execution, messages, and path queries such as `appdir`, `versiondir`,
and `persistdir`. Scoop's `ensure` helper creates a directory only under the
package payload or persist directory and returns its resolved path. The
read-only `is_admin` and `friendly_path` helpers are also available. The
`Get-EnvVar` helper reads raw environment values when its requested scope
matches the active operation scope. Mismatched scopes are rejected explicitly.
Lifecycle sessions route reads through Rust and use the caller's explicit
`EnvironmentTarget` (defaulting to `HKCU\Environment` for user operations).
Standalone PowerShell sessions retain the direct current-user registry fallback.
Lifecycle reads support `REG_SZ` and `REG_EXPAND_SZ` values up to 64 KiB and
return their text without expanding `%NAME%` references; other registry types
fail explicitly.
`Find-BucketDirectory [-Name main] [-Root]` is a read-only lifecycle helper.
It resolves only a case-insensitive name in the selected Dokan root's registered
bucket list, and returns null for unknown names or unavailable/invalid checkouts.
By default, modern buckets resolve to their `bucket` manifest directory and
legacy buckets to their checkout root. The `-Root` switch returns the canonical
registered checkout root, including for modern buckets whose `scripts` assets
are outside `bucket/`. It does not fetch, repair, or execute bucket assets.
Standalone helper sessions reject the request because they have no explicit
bucket registry. During package installation and candidate update hooks,
Dokan snapshots the app manifest, direct files in `scripts/`, and any matching
`scripts/<app>/` directory into `generations/<gen>/bucket-assets/` (up to 256
files, 16 MiB total, and depth 16, rejecting links/reparse points) and records
the bucket's `source_identity` (name, source URL/path, Git revision when
available, and layout) plus SHA-256 digests in `install.json`. Uninstall and
old-package update hooks verify every retained asset digest and serve
`Find-BucketDirectory` for that bucket from the retained snapshot, so removal
keeps working even after the bucket is updated or removed.
`Set-EnvVar` queues nonempty raw values during `post_install` when an explicit
environment target is configured and the requested scope matches the active
operation. `Get-EnvVar` in the same session sees the queued value immediately.
Dokan publishes it through its environment ownership journal after the hook
session succeeds. The last write to a name wins regardless of case. Mismatched
scopes, deletion, path-list variables, and names already managed by another
integration are rejected.

`rm_shim NAME SHIMDIR [APP]` is an uninstall/update-hook acknowledgment for a
shim already owned by the installed package. Rust checks the explicit Dokan
shim root, optional app owner, recorded alias, and actual hook phase. The
request does not mutate files: the existing journaled uninstall/update boundary
removes the old package's aliases or promotes a retained provider, and
`post_uninstall` cannot remove that promoted provider.

`unlink_persist_data @{ persist = ... } $dir` acknowledges Scoop's requested
unlink of persist mappings during `pre_uninstall`, `uninstaller`, or
`post_uninstall`. Rust requires `$dir` to be the old physical package payload
and every source/target pair to match a mapping recorded for that package.
Scalar, list, and two-item source/target tuple forms are accepted; a missing
`persist` value is a no-op. The helper does not remove files or links. Standalone
uninstall retires links at its existing journaled native removal boundary before
`post_uninstall`; update retires the old payload and links after old hooks and
successful candidate activation. Thus requests in hooks do not change when the
links disappear, and saved bytes remain in persist storage.

`Get-AbsolutePath` resolves paths that may not exist, and `fullpath` remains as
its compatibility alias. `Get-RelativePath` and `is_in_dir` provide bounded
path comparisons without requiring target paths to exist.
`Split-PathLikeEnvVar` partitions a semicolon-delimited value by ordered
PowerShell wildcard patterns, and `Get-CommandPath` resolves the first matching
application and aliases against the explicit session command search path. Both
are read-only. For launchers in Dokan's explicit user/global shim directories,
`Get-CommandPath` returns the native launcher executable path; it does not decode
the native `.shim` configuration or unwrap the command to its package executable.
It does not load Scoop configuration, probe a Scoop installation, or follow
Scoop's Sysnative shim fallback.
`installed` consults only the validated installed-version snapshot supplied to
the hook session and answers only when the requested scope matches the active
operation scope. Bucket-qualified names are reduced to their package name,
matching Scoop. The snapshot is taken before the hook, so a new package is not
reported installed during its provisional generation, while an update sees its
currently installed version. `currentdir` returns the selected scope's Dokan
`apps/<name>/current` path without checking whether it exists; it does not
resolve to the provisional generation or infer installation from directories.
Its optional scope accepts Scoop's positional boolean form or `-Global:$true`.
The global path uses the explicit `global_dir` context path (the portable root
for current Dokan operations). Both helpers use paths and state supplied by
Dokan and never probe a Scoop root, registry, or global installation.

`Get-AppFilePath APP FILE` returns an existing literal file beneath an
installed package's current payload, or `$null` when the package or file is
absent. It uses only the hook's installed snapshot and does not fall back to
Scoop or provisional generations. Wildcards, rooted paths, traversal, and
reparse-point descendants are rejected; the Dokan `current` junction itself is
allowed only after Dokan validates it against installed state. Lifecycle hooks
receive active payload paths from that validated snapshot; standalone PowerShell
sessions do not infer package paths from directories or host Scoop state.
`Get-HelperPath` resolves `Git`, `7zip`, `Lessmsi`, `Innounp`, `Dark`, and
`Aria2` from installed Dokan package snapshots. It prefers `innounp-unicode`
over `innounp` and `dark` over `wixtoolset`; Git prefers Dokan's installed
`git/cmd/git.exe` and then the first `git.exe` Application on the caller's
PATH. Missing helpers return `$null`. Pipeline input is handled one helper at a
time. The helper never downloads or installs tools, executes them, or consults
Scoop global state.
`Expand-7zipArchive` accepts 7z, ZIP-family (`.zip`, `.nupkg`, `.msix`), native
cabinet (`MSCF`) archive bytes, or PE images with an embedded `CABINET`
RCDATA resource, detected from content rather than the filename.
The same route handles ZIP overlays with absolute offsets, final WinZip sections
and CRC-protected NSIS LZMA installers (solid or non-solid, PE32 or PE32+).
NSIS extraction reads static file and directory records. It accepts UTF-16 and
ASCII paths, preserves `$PLUGINSDIR` literally and maps the install root to the
destination. For repeated destinations, the last distinct payload retains the
original name and earlier variants receive numbered suffixes such as `tool,1.exe`.
It does not run setup logic or generate uninstallers. Other NSIS compression
methods and dynamic path expressions remain unsupported.
It also accepts plain TAR and recognized compound TAR suffixes (`.tar.gz`,
`.tgz`, `.tar.bz2`, `.tbz2`, `.tbz`, `.tar.lzma`, `.tar.xz`, `.txz`, `.tar.zst`, `.tzst`).
The validated source basename selects the decoder. Standalone `.gz`, `.bz2`, `.lzma`,
`.xz`, and `.zst` streams produce one file with the final suffix removed.

`Expand-ZipArchive` accepts only ZIP-family bytes. Like PowerShell's
`Expand-Archive` on Windows, it writes Unix symlink entries as ordinary files
containing the target text. It never follows the target or creates a link.
Direct ZIP staging and `Expand-7zipArchive` reject these entries. All three
reject Windows reparse points and other special files.

Both helpers support ZIP Stored, Deflate, Deflate64, BZip2, LZMA and PPMd
entries. Encrypted archives,
split sets and RAR remain unsupported. Both accept literal archive
paths, including strings from the pipeline, during `pre_install` or an installer
hook. Each archive extracts beside itself unless `-DestinationPath` is supplied.
Both paths must stay in the provisional payload. Dokan stages the archive privately and checks the
destination for file collisions and reparse points before merging. Existing
ordinary directories can be reused. `-ExtractDir` selects a literal
archive-internal directory and places its contents directly at the destination,
without retaining that wrapper directory. A missing, non-directory, or unsafe
selector fails before destination mutation. Empty `-ExtractDir` behaves like an
omitted selector, matching Scoop's falsy empty-string behavior. Native 7z and CAB
decoders process every archive entry and verify its integrity, including
entries outside the selected subtree. Wildcards, custom switches, and overwrite
modes are not supported. Unlike Scoop's ZIP helper, `-Force` is not
supported: Dokan preflights collisions and never overwrites existing files.
`-Removal` defaults to false and accepts PowerShell
boolean binding, including `-Removal:$false`. When true, Dokan removes only the
literal source archive after staging and merging succeed, and only if the
operation has not been cancelled. The source is revalidated inside the payload
and checked against the opened file before deletion. Failures and destination
collisions leave it in place; other payload files are untouched.
`Expand-MsiArchive` reconstructs file payloads from self-contained MSI packages
using their embedded cabinets, without invoking `msiexec` or installer actions.
By default it flattens the MSI `SourceDir` tree; `-ExtractDir` selects a literal
subdirectory under `SourceDir` and also flattens that selection. External cabinet
media is rejected without probing local paths, and `-Switches` is unsupported.
It follows the same staging, merge, cancellation, collision, and opt-in `-Removal`
rules as the ZIP helper.
`Expand-InnoArchive` extracts only embedded Inno user files through the native
checksum-verifying reader and never executes setup code. Its default selector is
`{app}`, so the selected application files are flattened into the destination.
A relative `-ExtractDir` selects beneath `{app}`; a literal Inno constant such as
`{tmp}` selects that constant directory directly. A member rooted at a leading
`{code:Identifier}` is represented as the literal `{code_Identifier}` path for
Windows-safe staging; the code is never evaluated. Other colon-containing,
malformed, or unsafe member paths remain rejected. Unsupported switches, encrypted
or redirected members, split slices, and external setup data fail explicitly.
It shares the same payload scope, no-clobber merge, cancellation, and `-Removal`
semantics as the other archive helpers.
`Expand-DarkArchive` extracts payloads from contiguous WiX Burn v2
bundles with a UX CAB and an optional attached CAB. It keeps the manifest at
`UX/manifest.xml` and uses `SourcePath`/`FilePath` mappings for UX files under
`UX/` and attached files under `AttachedContainer/`. Distinct payload IDs can
share an output path only if the decoded bytes match. The XML reader rejects
DTDs and does not resolve custom entities. Payloads marked external are omitted
without probing their paths. Split containers and other Burn versions are
rejected. Certificate framing and envelope ranges are checked for supported
signed layouts. Extraction does not verify Authenticode or establish publisher
trust. The bundle is never launched. It follows the same
payload containment, no-clobber merge, cancellation, and opt-in `-Removal` rules
as the other archive helpers. Custom switches are unsupported.
`movedir $from $to` is supported during `pre_install` and installer hooks for
ordinary directories inside the same provisional payload. It flattens the source
directory's contents into the destination, allowing existing ordinary directories
but never replacing an existing file or directory entry. Both paths are checked
against payload boundaries and reparse points before mutation. Existing
source/destination ancestors are canonicalized to account for Windows casing and
short-name aliases. The payload root cannot be the source. External paths,
persist paths, and overlapping paths are rejected, except when moving a source
subdirectory into an ancestor. Dokan preflights the merge, copies file contents,
and removes the source only after the merge completes. Cancellation waits for the
native filesystem worker to settle before lifecycle rollback.
`persist_data @{ persist = ... } $original_dir $persist_dir` during `pre_install`
or an installer hook merges the supplied outer persistence entries into the
effective recipe. Both paths must match the active lifecycle paths. Rust validates
the resulting mappings and prepares/applies their links at the native lifecycle
boundary; PowerShell does not create links. The mapping becomes visible after
`pre_install`/installer completes, so a hook must not assume it is linked
immediately after requesting it.
`persist_permission -Manifest $manifest -Global:$isGlobal` validates that its
requested scope matches the active operation during `pre_install`, installer,
and `post_install` hooks. User-scope calls are no-ops matching Scoop. For global
installations with persistence mappings, native code applies an idempotent
inheritable Users modify ACE on the package's `persist/<app>` directory.
`shim $path $global $name $arg` queues a command alias during `post_install`
when its requested scope matches the active operation. It requires the Dokan
launcher and a literal EXE, COM, BAT, CMD, or PS1 target inside the candidate
payload. The name defaults to the filename stem. Script targets generate owned
command wrappers alongside the native shim config. Dokan publishes the alias
after the hook succeeds and tracks it for update and uninstall. Mismatched
scopes, external targets, and existing aliases are rejected.

`rm_startmenu_shortcuts $manifest $global $architecture` acknowledges removal
of owned Start Menu shortcuts during `pre_uninstall`, `uninstaller`, or
`post_uninstall`. Rust verifies the requested scope matches the operation and
that every named shortcut is owned by the installed package; native lifecycle
code performs the actual deletion.

Additional Scoop utility helpers available in `compat.ps1` include `fname`,
`strip_ext`, `strip_filename`, `strip_fragment`, `sanitary_path`,
`is_directory`, `Test-CommandAvailable`, `Test-GitAvailable`,
`Test-HelperInstalled`, `file_path`, `debug`, `run`,
`Get-DefaultArchitecture`, `Format-ArchitectureString`, and `Out-UTF8File`
(writing UTF-8 without BOM across Windows PowerShell 5.1 and PowerShell 7).

`ConvertToPrettyJson` is available for recipes that serialize edited manifests.
It accepts pipeline input, applies Scoop's `normalize_values` rules to writable
properties of `PSCustomObject` inputs (including multiline strings becoming
trimmed arrays and singleton arrays becoming scalars), then uses
`ConvertTo-Json -InputObject` and a bounded-linear `StringBuilder` formatter.
Hashtable/dictionary and scalar inputs are serialized without mutation, and an
explicit top-level array remains one JSON array. This covers recipe shapes such
as JetBrains Toolbox's nested settings hashtable and ydl-ui's pipeline hashtable.
The
formatter preserves JSON string escapes exactly, including escaped quotes and
control characters, rather than decoding them as Scoop's pinned formatter does.
It emits four-space indentation and CRLF line endings on both PowerShell 5.1 and
7. This intentionally differs from Scoop for empty containers (rendered compactly)
and escaped string contents (kept JSON-safe); it does not reproduce Scoop's
PowerShell 7-specific JSON serializer behavior.

`Add-Path` helper supports `PATH` entries for the active operation scope and
records them in the effective recipe for native journaled publication and
uninstall. `Remove-Path` removes those entries from the current hook process
while native uninstall removes the owned entry. Mismatched scopes and non-`PATH`
helper targets are rejected. The exact tested subset is in
[`compat.ps1`](../crates/dokan-core/src/powershell/compat.ps1) and the pinned
fixture documentation.

Typed helper events and PowerShell error records are available to Rust callers
through a bounded receiver. They carry metadata, not a second copy of console
output. The caller drains them while a phase runs. PowerShell retains ownership
of its normal console formatting and stream behavior.

Mutating helpers that need journaled native changes must be handled by Rust
operations. A helper that requires an unavailable handler fails explicitly;
Dokan does not silently skip it. Live raw stdout/stderr events are not exposed;
the process returns bounded captures when it settles.

## Compatibility and limits

The adapter preserves literal script text and validates effective manifest
snapshots before the next lifecycle step. Typed parsing or snapshot validation
does not by itself guarantee that every recipe field or helper is executable.
Unsupported required behavior must fail rather than be treated as a successful
install.

The pinned Scoop reference establishes behavior for the tested subset. It does
not establish full Scoop equivalence or support for every real-world recipe.
Fixture scope and provenance are described in the
[Scoop fixture README](../crates/dokan-core/tests/fixtures/scoop/README.md).

Session output, control frames, snapshots, diagnostics, and execution time are
bounded. These limits govern Dokan's transport and retained data, not memory,
filesystem writes, or network activity initiated directly by a recipe.

For workspace checks and PowerShell compatibility tests, see
[Contributing](../CONTRIBUTING.md#build-and-validate).
