# Batch uninstall

`PortableInstaller::uninstall_many` retains one operation lease for the batch and
returns outcomes in request order. Execution removes selected dependents first,
using argument order among ready targets. Unselected or failed dependents remain
blockers. Duplicate canonical targets receive per-request errors. The CLI uses
this API, while single-package APIs remain available.

The batch recovers once and builds a validated reverse dependency inventory.
Before removal, each current target is reloaded and checked against its admission
snapshot. Committed hook-free removals update edges in memory. Hooks and uncertain
failures rebuild live metadata, retaining initial generation snapshots. Corrupt
inventory blocks remaining work. Ordinary missing or required targets do not
trigger unnecessary full rescans. The operation lease remains held across hooks
and callbacks, while writer leases protect only short state changes.

## Local release measurement

```powershell
cargo +stable nextest run -p dokan-core --release --test dependency_install --locked --offline --run-ignored only --no-capture batch_uninstall_benchmark
```

The ignored benchmark installs 64 independent checked plain-file packages from a
loopback server in an owned root. Setup, transfer and installation are outside the
timed removal interval. It compares 64 calls to the existing single-package API
against one batch call. Both must remove every package successfully.

On Windows x64 with Rust 1.99.1 on 2026-11-01, the single-call loop took 5.918 s
and the batch took 2.745 s. These are separate warm local samples with concurrent
build activity, not a controlled general speed claim. The regression suite checks
one inventory load for a hook-free diamond and holds an unrelated manifest locked
between successful removals to prove that it is not reopened.

Coverage also includes reversed arguments, external dependents, duplicate/missing
targets, cancellation, empty batches, failed hooks on both available PowerShell
engines, admission metadata changes, cycles, lease exclusion, fail-closed corrupted
inventory, purge through CLI/core lifecycle tests and unchanged journal recovery.
