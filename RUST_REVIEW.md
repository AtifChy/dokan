# Rust skills review snapshot

This is a point-in-time review of the checkout on 2026-10-25 against `rust-best-practices`,
`rust-patterns`, `rust-async-patterns` and `rust-testing`. Repository requirements
take precedence over illustrative skill examples. This covers the three crates and
their ownership/error/async boundaries, without a coverage or speed claim.

The implementation has changed since this review. Findings and pending items
below describe that reviewed snapshot, not current feature support. See
[`TODO.md`](TODO.md) for the current implementation checklist and
[`ARCHITECTURE.md`](ARCHITECTURE.md) for current system boundaries.

## Findings implemented

| Area | Change and evidence |
| --- | --- |
| Real callers | Core portable installation/recovery and user-applied CLI bucket/discovery/portable adapters are active, with binary tests. |
| Captured recipes | Consume `LoadedPackage::into_parts()` and move its recipe into `install_loaded`. A regression changes the source file after loading and proves execution uses the captured recipe. |
| Artifact ownership | One installer `Input` enum owns a cached reader or completed download. Consume cached handles directly and retain download cleanup guards through staging. Cache errors preserve usable downloads. |
| Repeated work | Construct one cache-publication plan per package rather than per artifact. Avoid whole-manifest clones and serialization/reparsing to drive execution. |
| Cache controls | Derive the checked key together with the bypass decision. Private checked lookup receives that key, removing repeated derivation and two assertions. |
| Verifier state | Pair the expected digest and concrete hasher in `Check::Digest`, or retain an explicit bypass reason. Remove optional-hasher and checked-length assertions. Existing digest/streaming regressions remain green. |
| Errors | Keep concrete thiserror errors and source chains. New installation code has no unwrap/expect outside tests. Partial failure survives closed stdout. |
| Path output | Use dunce for text/error formatting and PowerShell invocation paths that need provider-compatible syntax. Preserve structured paths, error sources, recipe strings and machine-readable source paths. Test Unicode, required namespace syntax and rejected operands. |
| Async boundaries | Transfer I/O stays async. Recipe/cache/hash/staging/sync/state work uses bounded, awaited blocking phases. Activation locks are never held across awaits. The CLI constructs a runtime only for installation. |
| Cancellation | Signal the existing token on Ctrl-C and await owned work. Once intent is journaled, settle the coherent mutation rather than cancel halfway. |
| State safety | Bound metadata/tree work, reject existing reparse points and foreign installation directories, and publish records with payload. Test journal recovery after process interruption. |
| Testing | Use temporary owned roots, local repositories, inert loopback payloads, deterministic gates and deliberate child-process exits. Only generated recipe hooks and inert fixture applications run. User buckets and the user environment registry key are untouched. |
| Dependencies | Core uses tracing macros and bytesize for enabled diagnostic formatting. bytesize adds no transitive dependencies or optional features and supports Rust 1.85. CLI owns formatting/filtering and enables Tokio signal support. Test dependencies provide local Git/ZIP/HTTP fixtures. Cargo.lock records the additions. |
| Storage names | Module-local constants define file/directory names, database extensions and temporary prefixes without changing on-disk layout. |
| Diagnostics | Core tracing macros preserve async/scoped blocking context. CLI owns the subscriber and environment policy. Git transfer/checkout counters are throttled, with phase boundaries and local callback/privacy regressions. |

The redundant global request counter was removed before this change.
`max_active_files` is the global active-file limit. Per-host limits, total byte
budgets, expansion limits and state-tree limits cover different resources and
remain separate.

## Decisions retained

- Transfer, cache-copy and staging verification protect separate public API
  inputs. An old verified flag cannot establish current file integrity. Removing
  those passes needs a stronger ownership/stability contract and measurements.
- The concrete streaming hasher stays inline. Its large enum variant has a
  documented `#[expect]` to avoid allocating per verified artifact. Captured
  source manifests are boxed at the mixed input queue because they are much
  larger than a path. Neither choice establishes a measured speed improvement.
- The cache-publisher test must collect spawned handles before joining them.
  Clippy's lazy-iterator suggestion would deadlock the first worker at its
  two-worker barrier. Its expectation documents that requirement. Staging's
  explicit budget parameters also use documented expectations.
- Existing scheduler and graph assertions express private construction
  invariants. They do not replace external-input validation. This pass does not
  add a generic error/state framework to rewrite those modules.
- Keep typed CLI errors despite optional anyhow examples in the skills. Keep
  concrete modules/enums rather than adding traits, mock libraries or generic
  type-state builders without a real substitution boundary.
- Shared cache file leases deliberately preserve resource ownership through a
  transfer batch. Short exclusive activation locks stay inside blocking phases.
  No blocking mutex guard is held across network awaits.

## Validation and limits

```powershell
cargo +nightly fmt --all --check
cargo +1.90.0 test --workspace --all-features --locked --offline
cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings -W clippy::redundant_clone -W clippy::needless_collect
```

The active Windows x64 workspace passes **375 tests**, including installation,
state/current-link recovery, native launchers, discovery, portable CLI workflows,
diagnostic context/privacy and Git throttling/shallow-safety tests. Existing
manifest, graph, digest, transfer, cache and ZIP suites remain included.
Formatting and the Clippy command above pass.

General Scoop installation remains pending. The executor supports all six script phases,
persistent data, user env_set, native EXE/COM shims and current links.
Dependencies, native installer files/arguments, PATH, shortcuts/modules, script wrappers,
upgrades/reset, global installation, source revision reconciliation and released
state migrations remain pending.

Journal recovery covers process interruption at recorded boundaries. Power-loss
durability and orphan installation workspace/preparation cleanup without committed
intent remain pending. Recognized abandoned clone, bucket registry and installation
metadata temporaries are recovered under their operation-specific leases. Private roots must stay stable against concurrent hostile edits. CI,
coverage percentages, live HTTPS/proxy behavior and release performance remain
unmeasured. See [TODO.md](TODO.md) for completion status.

New HTTPS bucket clones request depth 1. Local-file clones retain full history.
A manual smart HTTP fixture verified one initial commit, four commits after
three upstream changes, no-op refreshes, and preservation of dirty/local/rewritten
history and registry revisions. That isolated reference allowed loopback HTTP
solely to exercise Git's real HTTP backend. Production HTTPS policy remains
unchanged. No live TLS/proxy or throughput benchmark is claimed.

## PowerShell session review

The explicit session adapter uses concrete context/options/results and thiserror
failures. It retains the original source separately from each validated effective
snapshot and reuses one process, without cloning an entire manifest to drive the
worker. Protocol frames, snapshots, process output and timeouts are bounded.
Blocking temporary-directory creation and snapshot handle inspection run away
from async network workers. The core owns no runtime, subscriber or global config.

Windows interop is limited to pipe ACL construction and snapshot handle checks,
with documented pointer/handle lifetimes. Tokio supplies the asynchronous pipe.
Tests cover owner connectivity, duplicate pipe creation, invalid framing and
handshakes, hard-link/oversized snapshot rejection, exit/cancellation and dropped
future cleanup. Pinned Scoop functions provide a separate behavior reference
for hook contexts, scopes, helpers and mutations on both local PowerShell engines.
The full minimum-compiler suite has 375 passing tests. No throughput, startup or
memory improvement is claimed. Live raw output events, native helper RPC and the
native installer files remain pending. The installation engine connects all
script phases, persistence and user environment values to this adapter.

Structured helper messages and error records now use a bounded Tokio receiver.
Display sends do not await consumers. Queue drops and aggregate diagnostic bytes
are counted separately from raw process output. Terminal errors retain their
bounded metadata in the returned failure, including when the display queue is
full. A large manifest-validation source is boxed only on that exceptional path
to keep the expanded session error compact. No new dependency was added.

PowerShell owns helper formatting and information-stream behavior while typed
events supply Rust diagnostic metadata. Additional regressions check stream
redirection and abort console output/exit codes when metadata events are dropped.
Natural terminal exit is awaited within the cleanup deadline before forcing job
termination, with explicit cancellation still interrupting that wait.

## Native command review

Generation paths are nonce-based and independent of upstream version syntax.
Current targets are checked against their recorded generation, while ordinary
payload/control traversal continues to reject reparse points. The journal covers
generation, link and command publication/removal. Real child-process exits test
every recorded boundary, and regressions cover partial pairs, changed command
files and interrupted junction removal.

The separate launcher crate shares only sidecar data with the core. It uses
bounded JSON input and documented Windows pointer lifetimes, preserving raw
UTF-16 caller arguments without invoking a shell. Core code preflights effective
bin entries, records fingerprints and checks conflicts before requests and again
under the writer lock. The CLI native ZIP fixture verifies the whole path in a
Unicode temporary root and reuses its checked cache offline. Native script
wrappers, persistent PATH edits and remaining PowerShell lifecycle phases are pending.

The CLI now passes the selected root directly to InstallStore, avoiding the
duplicate apps directory. Initialization checks reserved namespace ownership
without claiming sibling bucket/user files. Core and binary tests assert flat
apps/shims paths and preservation of occupied namespaces. The validated layout
identifies installation state without a separate root marker file. Development migration handling remains deferred.
