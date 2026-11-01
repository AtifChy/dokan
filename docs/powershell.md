# PowerShell subprocess architecture

Status: managed subprocess supervision, explicit file invocation and a persistent
hook session with a private control pipe and typed diagnostics are implemented.
All six script phases, persistence, user env_set, recipe PATH additions, shortcuts,
modules and expanded notes are connected to installation and removal. Typed helper
RPC and an explicit managed process dispatcher are implemented for session callers.
Native installer files and arguments use the lifecycle process dispatcher.
Journaled mutating integration helpers and live raw output events remain pending.
[TODO.md](../TODO.md) owns completion status and [PLAN.md](../PLAN.md) owns order.

## Decisions

- Execute the real PowerShell engine in a child process owned by `dokan-core`.
- Use Tokio with `process-wrap` for process supervision and Windows Job Objects.
- Keep one session for one package install or uninstall operation, with at most
  one phase executing in it. Start lazily when the operation needs PowerShell.
- Initially serialize package mutation and script sessions. Retain concurrent
  downloads and bounded extraction. Do not introduce a global worker daemon.
- Keep downloads, integrity checks, native integration, installed state and
  recovery decisions in Rust. PowerShell supplies recipe language compatibility.
- Keep the current unsupported-capability checks until each required execution
  feature and its recovery behavior have been implemented and tested.

No embedded CLR, managed helper application, PowerShell interpreter, separate
execution crate or general execution-backend trait is needed for this design.

## Ownership and modules

The process foundation, file adapter and session transport are implemented. The
PowerShell directory has these boundaries:

```text
crates/dokan-core/src/
  process/
    mod.rs          implemented command, limits, captured output and typed errors
    windows.rs      implemented process-wrap supervision and bounded pipe reads
  powershell/
    mod.rs          options, session interface, phase/context/result types, errors
    protocol.rs     bounded control messages and framing
    session.rs      persistent worker, context, snapshots and cleanup
    events.rs       hook phases, structured diagnostics and event counters
    pipe.rs         current-user/SYSTEM ACL and local pipe creation
    bridge.ps1      embedded worker entry point and hook invocation
    compat.ps1      the supported Scoop helper functions
  install/
    lifecycle.rs    ordered script phases, saved context and native integration boundaries
    engine.rs      package orchestration
    state.rs       installation records, leases and recovery journal
```

The PowerShell module transports and executes explicit requests. It does not
select roots, resolve packages or mutate the installation registry by itself.
The install lifecycle driver owns those decisions and authorizes helper actions.
Use concrete types and ordinary functions. Keep transport details private until
real callers establish a useful public API.

The implemented foundation is `run_process(&ProcessCommand, ProcessLimits,
&CancellationToken)`. It returns exit status, raw bounded stream tails and byte
counts. Failures retain the primary structured cause, available output and any
secondary cleanup failures. The child starts with an empty environment and
closed stdin. Windows callers explicitly supply needed variables such as
`SystemRoot`. Non-Windows calls return an unsupported-platform error.

`run_powershell(PowerShellScript, ProcessLimits, &CancellationToken)` now launches
the explicitly selected `powershell.exe` or `pwsh.exe` through that runner. It
passes `-NoLogo -NoProfile -NonInteractive`, an optional process-local execution
policy override, then `-File`, the absolute .ps1 path and literal arguments.
The caller supplies the environment. This starts a process for a caller-owned
file and does not provide Scoop variables, helper functions or hook scheduling.

The caller supplies an engine executable, runtime, operation paths, environment
snapshot, limits and cancellation token. The CLI will resolve user configuration
and render events through a later implementation guide. The core does not print,
prompt, initialize a runtime/subscriber, or implicitly read global configuration.

```mermaid
flowchart LR
    Engine[Install lifecycle driver] --> State[Leases and journal]
    Engine --> Session[PowerShell session]
    Session --> Diagnostics[Bounded typed diagnostic receiver]
    Session <--> Control[Private local control pipe]
    Control <--> Bridge[PowerShell bridge]
    Bridge --> Hook[Recipe script block]
    Bridge --> Helpers[Scoop helper functions]
    Helpers --> Control
    Engine --> Native[Native integration operations]
    Hook --> Output[stdout and stderr]
    Output --> Drain[Bounded async output drains]
    Drain --> Events[Future raw output receiver]
```

## Engine and process lifecycle

Use an explicit absolute engine path. Windows PowerShell 5.1 is the initial
compatibility target. PowerShell 7 is an explicitly selected profile with its own
compatibility tests. Do not retry a failed hook using another engine. Package
architecture and PowerShell process architecture are separate inputs.

Launch using argument APIs, without a shell command string:

```text
<engine> -NoLogo -NoProfile -NonInteractive -File <owned-bridge> <bootstrap-path>
```

The bridge is an embedded dokan resource written into an owned operation
workspace. Bootstrap data contains the control endpoint and session nonce.
Manifest values and paths are data, rather than interpolated PowerShell code.
The startup handshake reports protocol version, engine edition/version and
process architecture. Reject mismatches before accepting an execution request.

Use a process-local execution-policy override only if selected by the caller's
engine options. Never change machine/user execution policy or automatically
elevate. Policy denial is an ordinary startup failure.

Wrap the command with `JobObject`, `KillOnDrop` and, when hiding a console window,
`CreationFlags`. Use these process-wrap wrappers instead of setting the underlying
Tokio creation flags or kill-on-drop option independently. Job assignment must
succeed before script execution. Do not silently fall back to an unmanaged child.

State transitions are `starting -> ready -> running -> ready -> closing -> closed`.
A failed, cancelled, timed-out or disconnected phase poisons the session and
allows teardown only. Reuse the session across phases of the same operation,
including installer scripts, so relevant objects and environment state survive.
Do not share sessions between packages.

Normal completion sends shutdown, closes the protocol, awaits the wrapped child
and settles the output-drain tasks. Require a successful worker exit as well as
validated phase responses. Cancellation, timeout, output-limit failure or protocol
failure terminates the job and awaits teardown within a separate deadline. Drop
provides a last-resort kill path, not the documented completion path. Every normal
engine exit path explicitly awaits session cleanup.

Initially, background children must finish with the operation. Automatic program
launch, elevated children, detached installers and service-brokered work require
an explicit later lifetime policy. Job Objects do not account for every external
process that an installer might cause to exist.

## Control and output

Use a dedicated, local, duplex Windows named pipe. Tokio supplies the async
server and the bridge uses .NET's built-in named-pipe client. Do not use stdout
for control frames or stdin for phase requests. Hooks and native programs may
write directly to the console or consume inherited stdin. Worker stdin is closed.

Create the server before spawning the child. Restrict access to the current user
and required system identity, reject remote clients and verify a random session
nonce. Keep any security-descriptor interop in one platform adapter if Tokio's
safe API cannot express it. This is process separation within a private-root
contract, not a sandbox against scripts running with the user's permissions.

Frames consist of a little-endian u32 byte length followed by UTF-8 JSON. Validate
length before allocating. Use Serde's tagged message enums and one protocol
version negotiated at startup. A session has one active phase and monotonic
request IDs. Reject unknown messages, stale IDs, repeated completion and unexpected
helper replies. Session failure never becomes successful execution.

Implemented messages cover startup, run-phase, helper messages, captured error
records, phase-complete, phase-failed, shutdown and helper-call/reply RPC.
Helpers use monotonic phase-local call IDs and at most 256 calls per phase.
Each action shares the phase deadline and receives a child cancellation token.
Cancellation is signalled before bounded action cleanup is awaited.
Keep large manifest/context snapshots
in bounded files inside the owned workspace. Messages reference only filenames
assigned by Rust. The parent opens its expected paths and rejects links, outside
paths or oversized results instead of trusting a worker-supplied absolute path.

Read stdout and stderr concurrently as bounded byte chunks. Keep bounded tails
for diagnostics and a bounded caller-facing output channel. Track total emitted
bytes even when a consumer is slow. Display chunks may be dropped with an explicit
count when the receiver is full. Never drop control completion or failure data.
Exceeding the total output budget terminates the phase rather than growing memory
or disk indefinitely. Do not collect unlimited `Command::output()` results.

Control and snapshot files use explicit UTF-8. Write the static bridge with an
encoding Windows PowerShell 5.1 can read deterministically. Preserve literal hook
text and join script arrays with CRLF. Invoke the complete block rather than
executing individual lines. Retain raw stdout/stderr bytes and decode for display
at the caller boundary, since native tools can emit other encodings.

The runner/session return raw console captures at shutdown or on failure. The
session also exposes live structured helper messages and captured error records
through `take_events`. Live raw stdout/stderr events remain unfinished. The
control channel never uses stdout, stderr or stdin.

Proposed initial limits, to be verified with fixtures and measured workloads:

| Limit | Initial value |
| --- | --- |
| Active script sessions per mutation operation | 1 |
| Startup timeout | 15 seconds |
| Phase timeout | 15 minutes, explicitly configurable |
| Teardown timeout | 5 seconds |
| Control frame | 64 KiB |
| Context snapshot | 1 MiB |
| Effective manifest snapshot | Existing 1 MiB source-manifest limit |
| Combined stdout/stderr per session | 8 MiB |
| Retained tail per stream | 64 KiB |
| Structured display queue | 32 events, configurable up to 1024 |
| Aggregate diagnostic frames per session | 8 MiB, including frame headers |
| Helper message text | 8192 UTF-16 code units before JSON encoding |
| Error message / ID / stack trace | 4096 / 512 / 2048 UTF-16 code units |

Name limits and workspace components with constants in their owning modules.
Pipe reads, writes, helper replies and child waits all share the active deadline
and cancellation path. A stalled pipe must not bypass cancellation. Bound helper
request counts and individual native actions as part of the phase budget.
These limits bound dokan's transport and retained data, not arbitrary script
allocations, filesystem writes or network requests inside the worker.
The implemented runner caps configurable execution/cleanup timeouts at one day
and one minute, and each retained tail at 1 MiB. Zero retained bytes is allowed.
Its total output budget counts bytes read, including pending pipe bytes drained
during termination. It does not claim to count bytes never read from a child.

## Scoop compatibility contract

Pin the initial lifecycle reference to Scoop revision
`e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f`, matching the existing schema reference.
Fixtures establish the supported subset, rather than a claim of full equivalence.

Compatibility targets observable Scoop behavior, rather than its architecture.
The implemented context includes `$app`, `$version`, `$architecture`, `$global`, `$cmd`,
`$manifest`, `$dir`, `$original_dir`, `$persist_dir` and captured bucket/config
paths required by the supported recipe. The config object is `$scoopConfig`,
matching the pinned implementation. Scoop does not supply a general `$cfg`
variable. The caller supplies this object explicitly, rather than reading the
user's Scoop configuration. Missing required integrations must fail explicitly.

Keep one outer operation context and use Scoop's hook invocation scope behavior.
Reusing a process does not mean dot-sourcing every hook or exporting all local
variables into later phases. Object mutation and session environment changes
need scope regression tests. The bridge must also receive environment changes
made by Rust's native integration before the next phase.

The bridge reads the original captured JSON as a PowerShell object, preserving
extension values and literal templates. After each phase it writes a bounded
effective-manifest snapshot. Rust validates that snapshot and resolves later
integration fields from it. It does not reparse `ManifestInfo` reports.

The future lifecycle driver must retain decisions already made about package
identity, selected architecture, version, dependencies and downloaded artifacts.
Manifest mutations do not retroactively repeat completed downloads or change
the captured `$version` variable. Keep mutations visible for subsequent phases,
as Scoop does, and resolve later integration actions from the effective manifest.
Revalidate newly introduced execution requirements before using them.
Keep the original captured manifest in memory while validating the effective
execution document. Persist only the final validated recipe as `manifest.json`
with one fingerprint in `install.json`. Reject snapshots that cannot fit the
supported JSON representation without truncation.

The current session implements message helpers and supported path queries. Helpers such as `info`,
`warn`, `error` and `abort` must follow their Scoop meanings, rather than treating
every message as a terminating error. `appdir`, `versiondir` and `persistdir`
resolve using the caller-supplied Scoop/global roots and upstream string rules.
They are queries, not authorization to create version-named directories. Shared
integration helpers such as `shim` will send typed requests over the control channel. The future lifecycle driver validates,
journals and executes them through the same Rust operations as declarative fields.
The parent must service helper calls while a hook is running, rather than waiting
only for phase completion. Requests are bounded and processed one at a time.

Do not dot-source an installed Scoop tree, invoke a user's `scoop` executable or
silently emulate unsupported helpers as no-ops. Dynamic script analysis cannot
prove all helper calls in advance. Known unsupported capabilities fail preflight
and dynamically encountered unsupported helpers fail the phase.

Use the selected compatibility profile's error preferences. Bridge I/O uses
explicit terminating errors without globally imposing stricter preferences on
recipe code. Catch terminating script errors and preserve bounded error metadata.
Native installers and external-command helpers check their own exit codes and
allowed-code rules. Nonempty stderr or a stale `$LASTEXITCODE` is not sufficient
to determine phase failure. Direct native calls retain PowerShell semantics.

Phase success requires a matching completion message and validated snapshots.
Unexpected worker exit, including exit code zero before completion, is failure.
Keep spawn, handshake, script, native-exit, timeout, cancellation, output-limit,
protocol and cleanup failures distinguishable through structured thiserror types.
Tracing records package, phase, duration and byte counts. It does not log recipe
bodies, raw environment values or arbitrary script output automatically.

## Implemented adapter boundary

`PowerShellSession::start` accepts `SessionOptions`, `HookContext`, an original
`LoadedManifest` and a cancellation token. It writes bounded bootstrap/source
files into an owned temporary workspace, starts the selected engine and validates
the nonce, protocol, edition, version and pointer width. Supported profiles are
Windows PowerShell 5.1 and PowerShell Core 7 or newer. Tests exercise the engines
available on PATH, rather than assuming the selected executable's filename.

`run(HookPhase, PhaseContext)` executes one hook and returns a newly validated
`LoadedManifest`. `PhaseContext` updates `$dir` and explicitly selected process
environment entries. Other environment entries retain changes made by scripts.
The worker retains its original manifest object between calls. Hook-local
assignments do not replace it. No manifest inspection report drives execution.
The adapter validates snapshots, not installation plans or integration support.

Supported helpers are `arch_specific`, `Invoke-HookScript`, `Invoke-Installer`,
`substitute`, `Invoke-ExternalCommand`, `get_config`, `coalesce`, `info`, `warn`, `error`, `success`,
`abort`, `basedir`, `appsdir`, `shimdir`, `modulesdir`, `appdir`, `versiondir` and
`persistdir`. Installer/uninstaller scripts receive Scoop's installer scope,
including switch-valued `$global`, `$Path`, `$Name`, `$AppName`, `$type` and
`$installer`. Whole installer objects replace their root counterpart.
No native installer `file` or `args` are silently skipped.

Ordinary nonterminating errors, stderr and native exit codes follow PowerShell's
behavior. An unavailable command/helper fails the phase after error collection,
so a missing integration cannot become successful execution. This deliberate
failure is stricter than continuing after a missing command in Scoop. A terminating
error, invalid snapshot, bad protocol, cancellation, timeout or dropped phase
future poisons the session. `shutdown` requires a matching reply and clean worker
exit. `cancel` explicitly awaits teardown. Drop is the last-resort kill path.

Control frames are capped at 64 KiB and JSON snapshots at 1 MiB. Result files are
opened without following a final reparse point, checked through their live handle
and rejected if directories, reparse points or hard links. Reads remain bounded
if a file grows. The worker holds the temporary workspace until cleanup finishes.
Process output/time limits cover the whole session, with an additional timeout
on every phase exchange. Live raw output events remain pending.

`set_helper_handler` supplies an explicit async runtime dispatcher. No dispatcher
means helper actions fail the phase, even if the recipe catches their wire error.
`process_helper_handler` uses the managed process runner and explicit request
paths, environment and accepted exit codes. List arguments and a literal Windows
argument tail are separate and cannot be combined. The bridge retains the pinned
Scoop normalization and legacy quoting rules for `Invoke-ExternalCommand`.
Completed native output tails are written into new private files and replayed as
raw console bytes, preserving invalid UTF-8. Ordinary nonzero native exits retain
Scoop's false/continuation-code helper behavior. Spawn, I/O and supervision errors
retain typed Rust sources and fail the phase. `RunAs` requires existing elevation
and never opens a UAC relaunch. Install, update and removal supply this dispatcher
explicitly. No global handler or runtime is selected.

### Structured diagnostics for Rust callers

`take_events()` transfers a bounded Tokio receiver once. Drain it concurrently
with `run` to receive helper events during execution. A normal phase completion
keeps the receiver open for the next phase. Failure, shutdown or dropping the
session closes it after any queued events are drained.

Each `PowerShellEvent` contains a request ID, typed hook phase and one of:

- `Message { level, text, truncated }` for `info`, `warn`, `error`, `success` and
  the message printed by `abort`. Levels are typed values. An `error` helper
  message does not itself fail the hook.
- `Error { record, terminating }` for captured PowerShell diagnostics. The record
  contains message, exception type, fully qualified error ID, category, optional
  script/line/column, optional stack trace and a truncation flag.
Terminal frames or a closed control pipe can precede process reaping. Teardown
awaits natural worker exit within the cleanup deadline before forcing termination.
Explicit cancellation still interrupts that wait. `abort` retains its normal
process exit code and bounded console capture.

Helper messages arrive as they execute. ErrorVariable records are collected when
the hook returns or throws, including earlier nonterminating errors before a
terminating error. These are diagnostic records, not a promise that PowerShell
rendered them. Suppressed error records can still be captured. An uncaught error
also appears in `SessionFailure::Script(record)`, independent of the display queue.
ErrorRecord target objects and arbitrary PowerShell objects are not serialized.

PowerShell owns helper text, colors and information-stream behavior. Structured
events supply metadata for Rust diagnostics. Use raw captures for ordinary console
display and avoid printing the same helper text again from its metadata event.
Custom Rust rendering is deferred until the installation lifecycle has a caller.

Helper information records remain capturable with `6>&1`. Redirection can suppress
their console output while the separate metadata event still reaches Rust. A
recipe's own `Write-Host`, `Write-Output`, warnings and native stdout/stderr retain
their normal behavior. Console data is never interpreted as protocol JSON.

`HookResult.events`, `PowerShellSessionError.events` and `event_stats()` report
cumulative received events, dropped events and serialized diagnostic bytes.
The sender never waits for display capacity. A full or closed receiver drops
display events and increments the counter. Exceeding `max_event_bytes` fails the
session. A terminal failure can exceed the remaining diagnostic budget by its
single bounded frame, so its error record remains in the returned error.

Diagnostic strings are bounded before JSON serialization, with enough space for
worst-case escaping. Truncation preserves UTF-16 surrogate pairs. Control UTF-8
remains strict. Console encoding replaces invalid legacy formatting fragments
instead of throwing. Terminal failure data is sent before rendering stderr.
The core never automatically logs event text or error details through tracing.

For example, given a session, phase/context and a caller-owned `handle_event`:

```rust
let receiver = session.take_events();
let operation = async move {
    let hook = session.run(phase, context).await?;
    let output = session.shutdown().await?;
    Ok::<_, PowerShellSessionError>((hook, output))
};
let consume = async move {
    if let Some(mut events) = receiver {
        while let Some(event) = events.recv().await {
            handle_event(event);
        }
    }
};
let (result, ()) = tokio::join!(operation, consume);
let (hook, output) = result?;
```

The callback belongs to the Rust caller. This does not configure a CLI renderer
or tracing subscriber and adds no dependency beyond the already enabled Tokio
and Serde support.

The [pinned fixtures](../crates/dokan-core/tests/fixtures/scoop/README.md) document
the exact reference. Offline tests cover all six hook phases, root/architecture
fallback, empty script arrays, object replacement, context types, local scopes,
manifest mutation, environment patches, Unicode/literals, helpers, output and
failure/cancellation behavior. These are adapter tests, not installed-package
end-to-end tests. Stable paths and recovery remain prerequisites below.

## Stable paths and installation ordering

The executor uses nonce-named generation paths and a separately published current
link. `$original_dir` points at the stable generation payload and `$dir` changes
from that payload during pre-install to current during environment expansion.
The original recipe remains in memory during validation. Each completed
generation stores one `manifest.json` with the final validated values and one
fingerprint in `install.json`. Versions remain metadata rather than path components.

All six script phases are connected. An operation lease prevents concurrent
recovery while PowerShell runs. Installation and removal reuse one process each,
including installer/uninstaller file and script scope. Native files run through
the supervised process runner. PowerShell files execute inside the retained
session. File execution precedes the manifest script. Explicit relative `file`
paths and the first artifact filename when only `args` is set are supported.
Paths must remain within the payload without reparse points. Arguments substitute
literal `$dir`, `$global` and `$version` values using the pinned Scoop rules.
Scalar arguments become one element before PowerShell splatting, avoiding the
pinned implementation's character-by-character scalar splat.
Native files require exit code zero and are removed after success unless `keep`
is true. PowerShell files remain present, matching Scoop. Helper callers may
specify continuation codes through `Invoke-ExternalCommand`.

Install ordering:

1. Resolve, validate and freeze inputs, then download, verify and stage privately.
2. Reserve the package operation and journal preparation of its stable generation.
3. Run pre-install, validate staged input identity, then run the installer file and installer script.
4. Publish current and shims, expand/apply environment and publish persistence,
   recording reversible native ownership before post-install, including shortcuts,
   modules and recipe PATH entries.
5. Update the worker's phase context, run post-install and validate its result.
6. Await worker teardown, then commit the completed installed record and journal.

The record must not claim a completed installation while post-install or worker
teardown is outstanding. Failed installation attempts conditional native undo,
preserving persistent data and leaving recoverable intent if cleanup cannot finish.
Uninstall runs pre-uninstall and uninstaller before removing integrations and
the payload. Run post-uninstall after payload removal using the retained context,
manifest and worker workspace. Its working directory stays under temp/install,
so the live PowerShell process does not lock the deleted payload directory.
It must not depend on files already deleted with the package. Saved context and
architecture come from the installed record, independent of the source bucket.
The native-only synchronous removal API refuses recipes with removal scripts.
PortableInstaller::uninstall and the CLI execute them with explicit cancellation.
Purge is recorded only after post-uninstall and worker teardown succeed.

Local fixtures exercise file/argument substitution, native exit failure, `keep`
and `.ps1` installers on both engines. Ordinary argument lists and legacy literal
Windows command lines remain distinct in the process API.
Do not reorder persistence before pre-install or postpone every hook until the
end merely to reuse the current portable activation call.

## Leases and recovery

Recovery never evaluates a recipe. The existing journal and ownership records
cover these script boundaries without a second installation database:

| Journal operation | Recovery behavior |
| --- | --- |
| Pre-install preparation | Remove owned unfinished preparation |
| Install integrations started | Conditionally undo native effects and retain saved data |
| Install commit | Roll native publication forward after successful script teardown |
| Uninstall scripts started | Keep the installation and never replay the script |
| Native uninstall with post hook | Finish native deletion and retain saved data |
| Post-uninstall started | Keep removal complete and retain saved data |
| Final uninstall/purge | Finish the successfully authorized native removal or purge |

Each executed phase records its start and completion in the active lifecycle
journal. These markers never authorize replay of files or scripts.
Control protocol IDs are not durable recovery records. Pre/installer failure
publishes no final installation. Post-install failure undoes recorded native
integrations. Pre-uninstall/uninstaller failure retains the installation.
Post-uninstall failure leaves the package removed and preserves saved data,
including when purge was requested. An explicit retry can run a script again,
but recovery never does so automatically.

Use a separate operation lease for the initial serialized mutation lifecycle.
Hold the existing short state writer lock only while checking/publishing state.
Do not hold a filesystem/database transaction across arbitrary script execution.
Another process must respect the operation lease before recovering that work.
Native helper requests execute within the owning lifecycle, rather than launching
a nested dokan operation that attempts to reacquire its lease.

Recovery can reconcile recorded native directory/link actions. A phase marked
started without a validated completion has uncertain external effects. Mark it
as requiring recovery action, preserve relevant owned data and refuse automatic
hook replay or automatic activation. There is no general rollback for arbitrary
script writes to services, registry or unrelated paths. Failure of one package
still allows independent packages to proceed after teardown and lease release.

Bucket scripts/templates are also execution inputs. Record source identity and
revision, and retain the helper assets required by the supported recipe for
uninstall. A mutable local bucket cannot provide a historical revision by itself.
Define bounded asset capture before enabling recipes that require those assets.

## Dependencies and implementation slices

The runner now uses these declarations:

```toml
[workspace.dependencies]
process-wrap = { version = "10.0.1", default-features = false }
windows = { version = "0.62.2", default-features = false }
getrandom = { version = "0.4.3", default-features = false }

[target.'cfg(windows)'.dependencies]
process-wrap = { workspace = true, features = [
    "tokio1", "job-object", "kill-on-drop", "creation-flags",
] }
windows = { workspace = true, features = [
    "Win32_System_Threading", "Win32_Security_Authorization", "Win32_Storage_FileSystem",
] }
getrandom = { workspace = true, features = ["std"] }
```

The target declarations belong in dokan-core. Tokio's `process`, `net` and `sync`
features support process ownership, async named pipes and task coordination.
Reuse existing time/I/O support, serde_json, tempfile, thiserror,
tracing and cancellation token. Prefer supported platform bindings if pipe ACL
setup needs a small Windows adapter, without hand-writing Win32 declarations.

Process-wrap 10.0.1 documents Rust 1.87 as its minimum. Its Tokio frontend uses
Tokio/futures/indexmap and its Windows functionality uses the windows bindings.
It adds no PowerShell engine or CLR. Disable unrelated Unix wrappers and the std
frontend. The selected locked graph passes the full workspace suite on Rust 1.90.
Verify future updates against that minimum, since the crate's compiler policy
can change in later releases.
The direct windows dependency supplies the typed `CREATE_NO_WINDOW` constant used
by CreationFlags and shares process-wrap's selected bindings version. Its security
features create the current-user/SYSTEM pipe ACL, and filesystem bindings inspect
snapshot handles without unstable standard-library APIs. `getrandom` supplies
independent random pipe names and nonces. Version 0.4.3 was already present in the
lockfile. This slice adds a direct dependency rather than another transitive
package or native build requirement. No size or speed improvement is claimed.

| Slice | Deliverable | Execution gate |
| --- | --- | --- |
| 1, implemented | Bounded process-wrap runner plus explicit PowerShell file invocation, cancellation, output drains and cleanup | Synthetic worker fixtures and PATH-discovered PowerShell engine tests |
| 2, implemented | Control pipe, engine handshake, whole-block bridge execution, context/snapshot exchange and basic helpers | Offline comparisons against pinned Scoop functions on local PowerShell engines |
| 3 | Stable generations, current links, operation lease and interrupted-phase journal | Required before installation hooks |
| 4 | Native integration primitives, helper dispatch, validated mutations and retained bucket assets | Every required feature must have a tested implementation |
| 5 | Install/uninstall lifecycle connection and honest incomplete-state reporting | Isolated end-to-end fixtures, then a CLI guide |

Do not add placeholder modules, change capability gates or add these Cargo
declarations merely because this architecture exists.

Tests cover malformed/oversized frames, handshake mismatch, paths with spaces and
Unicode, multiline/here-string hooks, scope and manifest mutation, helper calls,
native exit rules, stalled control/output streams, timeout, cancellation,
descendant cleanup and abrupt termination at each existing portable journal boundary. Test default
fixtures without remote downloads, user recipes, elevation or the user's Scoop
root. Windows compatibility tests find powershell.exe/pwsh.exe on PATH and run
synthetic scripts against every available engine. No available engine is a setup
failure rather than a silent skip. The core does not perform that PATH lookup.
Benchmark cold startup, repeated phases, cached-package batches and combined
parent/worker memory before increasing concurrency or introducing worker pooling.

## References

- [Pinned Scoop hook and install ordering](https://github.com/ScoopInstaller/Scoop/blob/e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f/lib/install.ps1)
- [Pinned Scoop uninstall ordering](https://github.com/ScoopInstaller/Scoop/blob/e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f/libexec/scoop-uninstall.ps1)
- [PowerShell executable options](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_powershell_exe?view=powershell-5.1)
- [Tokio process commands](https://docs.rs/tokio/1.54.1/tokio/process/struct.Command.html)
- [Process-wrap wrappers and feature selection](https://docs.rs/process-wrap/10.0.1/process_wrap/)
- [Process-wrap Windows Job Object behavior](https://docs.rs/process-wrap/latest/x86_64-pc-windows-msvc/process_wrap/tokio/struct.JobObject.html)
- [Process-wrap compiler policy](https://docs.rs/crate/process-wrap/10.0.1)

## Script command wrappers

Manifest `bin` entries support EXE/COM, `.cmd`/`.bat` and `.ps1` targets. Each
command retains an owned launcher and bounded sidecar. Script commands also own
`.cmd` and UTF-8-with-BOM `.ps1` wrappers. PowerShell wrappers forward `$input`
when the caller supplies pipeline input, pass fixed and caller arguments as arrays
and return `$LASTEXITCODE`. Fixed strings use Windows argument parsing before
PowerShell literal quoting. Batch wrappers invoke the UTF-16 native launcher,
which preserves Unicode target paths without changing console codepages.

PowerShell script commands require the explicitly selected `InstallOptions`
engine. Batch commands use COMSPEC or cmd.exe from the explicit child environment.
The launcher supplies the legacy cmd.exe prefix/suffix separately from caller
arguments. Shell invocation still follows that shell's own quoting and CLI exit
rules, including explicit `exit $LASTEXITCODE` when using PowerShell `-Command`.

Missing bare payload names may resolve through the caller's PATH/PATHEXT. Absolute
external targets remain references and are never copied, removed or claimed as
owned files. Their generated wrappers and sidecars are owned. Foreign wrapper
replacements block uninstall before intent or hooks. Updates verify old ownership,
remove obsolete wrappers and preserve external files. No conflict backups occur.
