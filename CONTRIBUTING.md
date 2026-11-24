# Contributing

Read [ARCHITECTURE.md](ARCHITECTURE.md) for crate boundaries, [TODO.md](TODO.md)
for status, and [PLAN.md](PLAN.md) for sequencing. Repository agent guidance is
in [AGENTS.md](AGENTS.md).

## Development environment

The workspace declares Rust 1.93 or newer with edition 2024. Earlier targets checked
on Rust 1.90.0, and locked workspace tests pass on Rust 1.99.1 for
x86_64-pc-windows-msvc (2026-10-28). Windows is the
primary runtime target. automated minimum-compiler and additional-target CI
remain pending.

Use the committed lockfile. The commands below assume dependencies are already
cached. An initial dependency fetch requires network access. do not remove
`--locked` merely to make an unexpected dependency change pass.

Formatting uses the nightly pinned in `rust-toolchain.toml` because
`rustfmt.toml` sets unstable options. The release workflow installs the same
nightly with rustfmt.

```powershell
cargo +nightly fmt --all --check
cargo +1.93.0 check --workspace --all-targets --locked --offline
cargo +1.93.0 build --workspace --release --locked --offline
cargo test --workspace --locked --offline
cargo +1.93.0 test --workspace --locked --offline
cargo clippy -p dokan-core --all-targets --locked --offline -- -D warnings
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
pwsh -NoProfile -File scripts/test-install.ps1
```

The installer checks run offline against local release assets. Release assets are
built by `scripts/package-release.ps1` and published only by the `v*` tag workflow.
Bump the workspace version with `pwsh -NoProfile -File scripts/bump-version.ps1 X.Y.Z`,
which refreshes `Cargo.lock` and the version examples, then prints the tag steps.

With `pwsh` and a `nu` that supports `commandline complete` on PATH, run the
completion smoke tests in clean shell sessions:

```powershell
cargo test -p dokan-cli --test completions --locked --offline -- --include-ignored
```

Only `dokan-cli` uses `clap_complete` and `clap_complete_nushell`. The static
generators add no other packages to the lockfile and need no shell at build time.

The current checkout has 516 passing tests on Windows (2026-10-28), including
local sources, dependency graphs, digests, download filenames, verification
policy, concurrent loopback downloads, checked caching, ZIP staging and the
combined pipeline and core bucket lifecycle/storage. Layout tests assert the
seven top-level directories, initialization order and rejection of redirected
shared parents. Bucket regressions cover real abrupt clone exits, callback
cancellation and writer-locked temporary recovery. Additional bucket regressions
cover journaled add/removal, in-place refreshes, crashes
during rollback/cleanup, ordinary I/O failures and locked committed cleanup.
Workspace ownership tests cover live cross-process leases, corrupt claims, links
and repeated abrupt exits during orphan cleanup. Bucket tests construct local
Git repositories through git2, require no Git executable and make no remote
requests. Core installation tests exercise download, checked cache, staging,
activation/removal and offline reuse. Installation state tests
also cover dependency generation replacement and real abrupt-process activation
exits with retained edges and reverse-dependency protection. Dependency graph
tests cover source/architecture reuse, old records, chains/diamonds, independent
failures, cycles/conflicts, package/edge limits, cache reuse and cancellation.
Synthetic hooks execute owned dependency commands and consume committed
environment values on every available PowerShell engine. Installation state tests
exercise deliberate abrupt-process exit at each journal mutation boundary.
Update regressions cover named/all targets, more than 64 packages and direct
dependencies, mixed architectures, retained unchanged edges, source failures,
new/removed dependencies, force/nightly policy and pinned Scoop comparison/phase
fixtures. They exercise old/new hooks, rollback program copies, unchanged and
committed timestamps, foreign registry edits, removed dependency environment
values in later sessions, locked retirement, partial rollback deletion and
abrupt-exit recovery without script replay. Binary regressions cover refresh
failures, quiet recipe output, redirected counts and empty selections.
Native shim tests cover raw argument forwarding, Unicode, environment, working
directory, streams, exit codes, command ownership and partially published pairs.
Root-layout regressions assert packages live directly under `apps/<name>` and
commands under root-level `shims`, while sibling bucket/user data is preserved.
Windows path regressions check readable text/errors while retaining structured
paths, machine-readable source metadata, literal recipes and required namespace syntax.
Lifecycle tests verify one installed manifest containing validated hook changes
and recovery between manifest/record replacement. They exercise bat-style
all six script phases on both PATH engines, saved-source removal, persisted files
and directories, conditional registry undo, failed hooks, late cancellation and purge.
Abrupt-exit fixtures cover reversible post-install and both removal boundaries,
without replaying scripts or purging data after a failed post-uninstall.
Registry tests use private HKCU test keys and never HKCU/Environment.
Common-integration regressions cover cookie redirects, notes on both PowerShell
engines, shortcut properties, module imports, individual PATH ownership, foreign
edits, update rollback and field removal, and real abrupt-exit native cleanup.
The binary shortcut test redirects APPDATA/LOCALAPPDATA into owned temporary paths.
Installation reporting tests check exact unsupported fields, architecture fallback,
original operand labels, debug-only source paths and zero requests for rejected recipes.
The CLI native workflow builds a ZIP fixture and runs it through both installed
aliases before uninstalling. Build the workspace so `dokan-shim.exe` is beside
`dokan.exe` when running that CLI integration test alone. Release distribution
must include both executables. The dependency hook regressions also require the
built launcher, running only a synthetic test executable through its owned shim.
Build the workspace before running `dependency_install` alone. The launcher has
no dependency on the package engine.
Building bundled libgit2 requires the native C toolchain. Cache process
tests launch this suite's own test executable,
including an intentional abrupt-exit fixture. Windows reparse tests use NTFS
junctions in owned temporary roots without admin elevation. Download tests bind ephemeral loopback ports and use explicit disabled
proxy settings. they require local socket access but never contact upstream
services. Tests do not modify the process proxy environment or user Scoop root.
CLI binary tests cover source management, root selection, cached search and
portable commands. CLI feature work is applied directly in `dokan-cli` with relevant core
integrations and runtime tests. Runtime and signal features of Tokio are enabled by the CLI, and its
test dependencies provide local Git, ZIP and loopback fixtures.
Core logging tests use scoped subscribers to verify source labels, caller context
through blocking workers, INFO/DEBUG/TRACE filtering, WARN recovery and omission
of recipe/download secrets. The capture
subscriber disables ANSI explicitly so assertions are independent of Cargo
feature unification and the terminal environment. Git logging
tests exercise real local clone/refresh callbacks and deterministic throttling
without sleeps. CLI logging tests cover level/module filtering, stderr output,
invalid filters, single error rendering and initialization after help/version handling.
Download progress tests cover overlapping transfers, known/unknown sizes, redirects,
verification failure and cancellation. A supplied clock verifies throttling without
sleeps. CLI tests use indicatif's in-memory terminal to check simultaneous rows,
log placement, redirected writes, disabled diagnostics and abandoned-row cleanup.
Regressions retain completed records through cleanup and later logs, cover unknown
and empty artifact totals, and distinguish shared success/failure flow summaries.
Shared-layout regressions check the 24-column minimum, long labels and opaque
Unicode versions, narrow-terminal package and bucket rows, and exact width
boundaries for dropping elapsed time and gauges. Script-block checks preserve
authored CRLF, empty lines and non-UTF8 bytes with outcome-styled vertical prefixes
and no headings.
Interactive command tests cover cached script installation,
removal and bucket mutations through an in-memory terminal, including bare update.
Reporting tests verify per-package stdout/stderr beneath the completed row, original
operand errors, retained failed-worker output, truncation warnings and suppression
of successful summaries after I/O failures. PowerShell tests run both available
engines and preserve recipe-authored text identical to helper framing.
ANSI colors are checked without changing the parent process environment.
Prefix checks distinguish dim success content from bright failure content and
reset prefix styling before text. Repeated terminal events do not duplicate rows
or captured output.
CLI regressions retain qualified installation operands while omitting redundant
bare names, describe implemented install capabilities in help, and place cache
warnings beneath successful bucket add/removal rows.
Summary regressions cover singular/plural counts, rejected requests, partial
install/removal/bucket updates, unknown-count failures, bucket names, one footer
separator and standalone empty-update results. Redirected transcripts remain
covered by the binary integration suite.
The cached reinstall test checks that fetching precedes download notifications and
installation starts only after transfers settle, while cache reuse has no transfer rows.
The subprocess suite launches only its own Rust fixture binary in owned roots.
It covers exact arguments/environment, closed stdin, bounded stdout/stderr tails,
nonzero exits, timeout, cancellation and Windows Job Object descendant cleanup.

PowerShell compatibility tests run automatically on Windows and execute only
generated scripts in owned temporary roots. They find powershell.exe and pwsh.exe
on PATH and test each available engine. At least one must be present. They never
discover or run recipes from the user's buckets:

```powershell
cargo test -p dokan-core --test powershell --locked --offline
```

A missing executable is a setup error. A failure in either discovered engine
fails the test, rather than retrying that script as a fallback. The core adapter
still takes an explicit engine path. PATH lookup belongs only to the test helper.
The four compatibility tests passed with both Windows PowerShell 5.1 and
PowerShell 7 on 2026-10-24.
Catalog tests cover direct/cached parity, loose metadata, nested precedence,
Git/local edits, format migration, corrupt rows/databases, byte budgets and NTFS
junctions. A Windows test denies reads on recipe files to prove that warm search
uses cached rows. Deterministic source changes verify that failed indexing keeps
the committed generation. Cache tests write only owned temporary paths and make
no remote requests. Workspace strict Clippy now passes. retain `-D warnings`.

## Choosing checks

- Parser/model change: run the affected manifest/entry/schema tests and core lint.
  run broader checks when public types or CLI consumers change.
- CLI behavior change: run binary integration tests and relevant parser tests.
- Future transfer/extraction/state change: test failure, cancellation, and recovery
  at the affected boundary using controlled temporary data.
- Documentation-only change: verify local links, commands, and status statements.
  Rust compilation/tests are unnecessary unless executable examples or code change.

Prefer observable behavior assertions over tests that repeat implementation
details. Preserve exact argument/script/template strings. Default tests must not
install applications, evaluate user recipes, contact real remote services, or
modify existing Scoop installations. Controlled synthetic hook tests use
explicitly selected PATH-discovered PowerShell engines and owned temporary roots.
The pinned [Scoop reference fixtures](crates/dokan-core/tests/fixtures/scoop/README.md)
are offline test data, not an installed Scoop dependency.

## Bucket sync measurements

The ignored local bucket-sync benchmark compares unchanged and changed four-bucket
batches with one and four workers, using small-file and large-object fixtures.
It creates owned temporary roots, contacts no network services and asserts no
wall-clock thresholds. See [method and results](docs/bucket-sync-performance.md).

```powershell
cargo test -p dokan-core --release --test bucket_sync sync_disk_benchmark --locked --offline -- --ignored --nocapture
```

## Rust skills checks

```powershell
cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings -W clippy::redundant_clone -W clippy::needless_collect
```

Read [RUST_REVIEW.md](RUST_REVIEW.md) for the reviewed scope, fixes, justified
exceptions and remaining limits. No coverage percentage or performance improvement
is claimed without measurement.

## Changes and documentation

- Keep CLI parsing/output separate from engine behavior.
- Preserve the promised Scoop command/flag surface. Track syntax and execution
  separately. generated help does not establish runtime support.
- Explain new dependency features and runtime/platform/build implications.
- Update the relevant TODO items and public behavior documentation with a change.
- Keep ignored `work/` scratch files and build output out of commits.
- Use Conventional Commit subjects, for example `feat(core): resolve local bucket
  dependencies`, `fix(core): preserve architecture URL fallback`, or
  `docs: document implementation milestones`.
- Keep commits focused and report tests actually run. A normal task does not
  authorize pushing or publishing. follow the user's requested Git scope.
