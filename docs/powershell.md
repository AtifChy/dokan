# PowerShell subprocess architecture

Status: managed subprocess supervision and explicit PowerShell file invocation
are implemented. The Scoop bridge and installation lifecycle remain pending.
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

The shared process foundation and the leaf `powershell.rs` invocation adapter
are implemented. Move that leaf to `powershell/mod.rs` when the protocol children
are introduced. The PowerShell directory below describes that next slice:

```text
crates/dokan-core/src/
  process/
    mod.rs          implemented command, limits, captured output and typed errors
    windows.rs      implemented process-wrap supervision and bounded pipe reads
  powershell/
    mod.rs          options, session interface, phase/context/result types, errors
    protocol.rs     bounded control messages and framing
    bridge.ps1      embedded worker entry point and hook invocation
    helpers.ps1     the supported Scoop helper functions
  install/
    scripts.rs      lifecycle driver and native helper request dispatch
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
    Session <--> Control[Private local control pipe]
    Control <--> Bridge[PowerShell bridge]
    Bridge --> Hook[Recipe script block]
    Bridge --> Helpers[Scoop helper functions]
    Helpers --> Control
    Engine --> Native[Native integration operations]
    Hook --> Output[stdout and stderr]
    Output --> Drain[Bounded async output drains]
    Drain --> Events[Caller-owned output receiver]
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

The bridge is an embedded Dokan resource written into an owned operation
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

Messages are limited to startup, run-phase, helper-call, helper-reply,
phase-complete, phase-failed and shutdown. Keep large manifest/context snapshots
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

The current runner returns final captures. Live output events, the dedicated
control channel and persistent PowerShell sessions belong to the bridge slice.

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
| Combined stdout/stderr per phase | 8 MiB |
| Retained tail per stream | 64 KiB |
| Output event queue | 32 chunks of at most 16 KiB |

Name limits and workspace components with constants in their owning modules.
Pipe reads, writes, helper replies and child waits all share the active deadline
and cancellation path. A stalled pipe must not bypass cancellation. Bound helper
request counts and individual native actions as part of the phase budget.
These limits bound Dokan's transport and retained data, not arbitrary script
allocations, filesystem writes or network requests inside the worker.
The implemented runner caps configurable execution/cleanup timeouts at one day
and one minute, and each retained tail at 1 MiB. Zero retained bytes is allowed.
Its total output budget counts bytes read, including pending pipe bytes drained
during termination. It does not claim to count bytes never read from a child.

## Scoop compatibility contract

Pin the initial lifecycle reference to Scoop revision
`e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f`, matching the existing schema reference.
Fixtures establish the supported subset, rather than a claim of full equivalence.

The context includes `$app`, `$version`, `$architecture`, `$global`, `$cmd`,
`$manifest`, `$dir`, `$original_dir`, `$persist_dir` and captured bucket/config
paths required by the supported recipe. `$cfg` is an explicit compatibility
projection of selected settings. It is not the user's Scoop configuration.
Missing required integrations or settings must fail explicitly.

Keep one outer operation context and use Scoop's hook invocation scope behavior.
Reusing a process does not mean dot-sourcing every hook or exporting all local
variables into later phases. Object mutation and session environment changes
need scope regression tests. The bridge must also receive environment changes
made by Rust's native integration before the next phase.

The bridge reads the original captured JSON as a PowerShell object, preserving
extension values and literal templates. After each phase it writes a bounded
effective-manifest snapshot. Rust validates that snapshot and resolves later
integration fields from it. It does not reparse `ManifestInfo` reports.

Freeze package identity, selected architecture, version, dependency graph and
download/integrity inputs before transfer. A hook that changes a frozen input
fails. Revalidate newly introduced execution requirements before using them.
Keep the original captured manifest and its fingerprint separately from the
effective execution document. Reject snapshots that cannot fit the supported
JSON representation without truncation.

Start with message helpers and supported path queries. Helpers such as `info`,
`warn`, `error` and `abort` must follow their Scoop meanings, rather than treating
every message as a terminating error. `appdir`, `versiondir` and `persistdir`
resolve from explicit Dokan state. Shared integration helpers such as `shim`
send typed requests over the control channel. The lifecycle driver validates,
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

## Stable paths and installation ordering

The existing executor moves a temporary payload into `apps/<name>/payload` and
has no current link. Hooks cannot simply be added before that move. A recipe can
write its expanded path into configuration that must remain valid afterward.

The prerequisite is an InstallStore generation layout with a stable payload path
and a separately published current link. Proposed paths relative to that explicit
store root are:

```text
apps/<name>/
  generations/<generated-id>/
    payload/
    manifest.json
    effective-manifest.json
    install.json
  current -> generations/<generated-id>/payload
```

Generation IDs come from Dokan. Upstream version strings remain metadata and do
not become path components. `$original_dir` points at the stable generation
payload. `$dir` uses that path before publication and the current link during
post-install. `appdir` returns the package directory. Version lookups use records
to find generation paths. Recipes that assume literal Scoop internal version
directory names need explicit compatibility tests and remain a known gap.

This is a proposed storage change, not an implemented layout or implicit migration.
Existing development roots need a deliberate reset or a separately implemented
conversion when this prerequisite lands. Do not silently delete or adopt them.

Install ordering:

1. Resolve, validate and freeze inputs, then download, verify and stage privately.
2. Reserve the package operation and journal preparation of its stable generation.
3. Run pre-install, validate mutations, then run the native or PowerShell installer
   and its installer script in the required order.
4. Publish current, apply shims, shortcuts, modules, environment and persistence
   in the pinned lifecycle order, recording native ownership and undo information.
5. Update the worker's phase context, run post-install and validate its result.
6. Await worker teardown, then commit the completed installed record and journal.

The record must not claim a completed installation while post-install or worker
teardown is outstanding. Failed integration leaves an explicit incomplete state.
Uninstall runs pre-uninstall and uninstaller before removing integrations and
the payload. Run post-uninstall after payload removal using the retained context,
manifest and worker workspace. It must not depend on files already deleted with
the package. Purging persistent data is a separate, explicit operation option.

Executable installer file/argument substitution, supported success codes, `keep`
and `.ps1` installers need their own fixtures. Do not shell-join native arguments.
Do not reorder persistence before pre-install or postpone every hook until the
end merely to reuse the current portable activation call.

## Leases and recovery

The current activation journal only describes directory mutations and rolls
those forward. Its recovery function must not start evaluating recipes.

Extend the authoritative operation state with prepared, phase-started,
phase-completed, integration-intent, integration-completed, failed and committed
boundaries. Write phase-started before dispatch and phase-completed only after
validating the response. Store bounded structured metadata, not whole output logs.
Reuse the journal and native ownership records instead of adding a second database
of installation truth. Control protocol IDs are not durable recovery records.

Use a separate operation lease for the initial serialized mutation lifecycle.
Hold the existing short state writer lock only while checking/publishing state.
Do not hold a filesystem/database transaction across arbitrary script execution.
Another process must respect the operation lease before recovering that work.
Native helper requests execute within the owning lifecycle, rather than launching
a nested Dokan operation that attempts to reacquire its lease.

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

[target.'cfg(windows)'.dependencies]
process-wrap = { workspace = true, features = [
    "tokio1", "job-object", "kill-on-drop", "creation-flags",
] }
windows = { workspace = true, features = ["Win32_System_Threading"] }
```

The target declaration belongs in dokan-core. Tokio's `process` feature is enabled.
Add its `net` and `sync` features when the named pipe and output events land.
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
by CreationFlags and shares process-wrap's selected bindings version. The lockfile
adds 12 package entries, including futures and Windows support packages, with no
new C build requirement or CLR. No size or speed improvement is claimed.

| Slice | Deliverable | Execution gate |
| --- | --- | --- |
| 1, implemented | Bounded process-wrap runner plus explicit PowerShell file invocation, cancellation, output drains and cleanup | Synthetic worker fixtures and PATH-discovered PowerShell engine tests |
| 2 | Control pipe, engine handshake, whole-block bridge execution, context/snapshot exchange and basic helpers | Controlled PowerShell compatibility suite |
| 3 | Stable generations, current links, operation lease and interrupted-phase journal | Required before installation hooks |
| 4 | Native integration primitives, helper dispatch, validated mutations and retained bucket assets | Every required feature must have a tested implementation |
| 5 | Install/uninstall lifecycle connection and honest incomplete-state reporting | Isolated end-to-end fixtures, then a CLI guide |

Do not add placeholder modules, change capability gates or add these Cargo
declarations merely because this architecture exists.

Tests cover malformed/oversized frames, handshake mismatch, paths with spaces and
Unicode, multiline/here-string hooks, scope and manifest mutation, helper calls,
native exit rules, stalled control/output streams, timeout, cancellation,
descendant cleanup and abrupt termination at each journal boundary. Test default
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
