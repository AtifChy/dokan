# Dokan maintenance audit

Snapshot: `d845767`. This is a review and proposed work order. [TODO.md](../TODO.md) remains the implementation checklist. No runtime changes were made.

## Fix first

| Priority | Finding and evidence | Acceptance criteria |
| --- | --- | --- |
| 1 | **Installer rollback can delete a working CLI.** [Backup](../install.ps1#L491) moves the shim first. If that fails, [rollback](../install.ps1#L522) deletes both destinations even though no CLI backup exists. Separately, [cleanup](../install.ps1#L381) removes wildcard matches before checking ownership. Both reproduced in isolation. | Track successful moves, restore only affected files and keep unresolved backups. Require evidence of ownership before stale cleanup. Fail each move in turn in a disposable root. Both original executable hashes, marker and unrelated files must survive failure and retry. |
| 2 | **Cache publication can lose the connection between verified bytes and the reader.** After a move, [publication](../crates/dokan-core/src/cache/mod.rs#L417) opens the path again and swaps handles without the identity comparison used at line 315. This matters if the path changes between move and reopen. Static finding. | Compare handles before the swap. On disagreement retain the original verified reader and report the publication failure. Cover replacement in a controlled fixture and retain the zero-copy normal path. |
| 3 | **Held dependencies can occupy multiple graph nodes.** [Binding](../crates/dokan-core/src/install/update/resolve.rs#L76) inserts before name reuse and the package limit. Traversal tracks node indices, so a shared held dependency can expand repeatedly. Static finding. | Apply capacity checks to every new node. Reuse held identities without fresh source reads. Verify a diamond, duplicate roots, conflicting requests in both orders and exact package limits. |
| 4 | **Truncation can turn valid output into a failed PowerShell frame.** [Notes](../crates/dokan-core/src/powershell/bridge.ps1#L158) and [hook output](../crates/dokan-core/src/powershell/compat.ps1#L146) cut UTF-16 pairs. Reproduced on PowerShell 7.6.11. | Share the surrogate-aware cutoff, handle zero remaining units, and test both engines at the per-line and aggregate boundaries. Preserve the truncation signal. |
| 5 | **Cache index writes can exceed the reader's count limits.** [Read](../crates/dokan-core/src/cache/mod.rs#L1235) enforces 100,000 keys and references per key. [Write](../crates/dokan-core/src/cache/mod.rs#L1253) checks only 16 MiB. [Repeated usage](../crates/dokan-core/src/cache/mod.rs#L799) rewrites even an unchanged index. Static finding. | Share count validation, reject before replacement and return early on an existing reference. Check exact limits, one over and unchanged file contents on failure. |
| 6 | **Scoopfile import contradicts itself.** [The warning](../crates/dokan-cli/src/commands/scoopfile.rs#L174) says holds are never restored, but the command attempts restoration for existing and newly installed packages. | Compute the held marker once. Check messages against stored state for both success paths and failed restoration. |

## Deduplication with low behavior risk

1. Reuse terminal `size_text` from CLI cache and info. Share `write_check_error` between status and update. Compare redirected output byte for byte.
2. Extract one private core metadata predicate from `cache/mod.rs:1197`, `cache/storage.rs:40`, `catalog/mod.rs:85`, `install/fs.rs:38`, `buckets/storage.rs:42` and `staging/mod.rs:240`. Move self-update and repository callers off `catalog::is_link`. Keep the caller's metadata acquisition, hard-link checks, containment and typed errors. Archive entry attributes are a separate input.
3. Share `staging/path.rs:87` and `powershell/session.rs:1398` for ordinal string equality. Preserve the ASCII shortcut. Keep native path validation and separator handling separate at `session.rs:1361`.
4. Remove redundant ownership copies in small changes. The opt-in Clippy run identified **13 production and 8 test locations**. Review moves against conditional compilation and early returns.

| Relative to `crates/` | Lines |
| --- | --- |
| `dokan-core/src/install/shims.rs` | 1273 |
| `dokan-core/src/install/state.rs` | 1632, 1672, 1756, 2836, 2915 |
| `dokan-core/src/powershell/session.rs` | 796, 812, 824, 842. These errors already own their strings. Adjacent borrowed errors still need conversion. |
| `dokan-terminal/src/progress/packages.rs` | 571 |
| `dokan-cli/src/commands/discover.rs` | 278, 282 |
| `dokan-core/src/install/state_tests.rs` | 661, 1426 |
| `dokan-core/tests/buckets.rs` | 1883 |
| `dokan-terminal/src/progress/tests.rs` | 86, 2017, 2089, 2246, 2274 |

## Performance work in order

| Workload | Change to evaluate | Evidence to collect |
| --- | --- | --- |
| Unchanged managed Git refresh | `catalog/persistent.rs:243,818` compares a stored manifest directory with the checkout root. Use the validated directory selector for `bucket/` layouts. | Count inventory walks for modern and legacy layouts. `tests/search_cache.rs:392` checks hits, which can also follow a full walk. Require zero walks on an eligible shortcut and reconciliation after changes or errors. Keep ordinary searches checking local edits. |
| Many roots with shared dependencies | Reuse `ExecutionGraph::needed` until failure state changes. | Compare traversal counts, release wall time and peak memory on independent roots and diamonds. Preserve exact blocker names and unaffected installs after early and late failures. |
| Hook output | Stream the currently materialized output and cap empty frames. | Measure peak memory and frame counts on large and empty lines. Preserve hook completion, stream order and terminating errors. |
| Multi-medium MSI | Replace the per-medium file scan with an ordered pass. | Count row visits and compare output, including tied sequences and uncovered files. Include single-medium cost. |

Use the existing [measurement commands](../CONTRIBUTING.md#measurements) and record toolchain, release profile, workload, cold/warm state and sample spread. No new timing measurements were taken. Keep concurrency, hashing, recovery checks and release flags unchanged during isolated comparisons.

## Coverage and verification

The 268 tracked paths include **180 Rust files** (92,256 lines including tests), 24 PowerShell scripts, one Nushell script and five workflows. The inventories cover 218 distinct paths individually, including every Rust file. The test review groups 29 fixture inputs, including eight PowerShell reference scripts. The remaining 21 documentation, artwork and license files are context or reference material outside the code cleanup inventory. Ignored scratch and build directories were excluded.

- [Installation, updates and recovery](install.md)
- [Cache, transfer, verification and staging](artifacts.md)
- [Buckets, search, manifests and resolution](sources.md)
- [PowerShell, processes, self-update, shared core, shim and build](runtime.md)
- [CLI, shell completions and terminal](interface.md)
- [Integration tests and fixtures](tests.md)
- [Installer, release scripts and workflows](automation.md)

Checks performed: tracked-file inventory, repeated eight-line windows for candidate discovery, source review, `cargo tree --workspace --locked --offline -d` and `cargo clippy --workspace --all-targets --locked --offline -- -W clippy::redundant_clone -W clippy::needless_collect -W clippy::perf`. Clippy completed with the 21 warnings above.

Two isolated probes supplemented static review. Running the installer cleanup and backup/rollback blocks on dummy files removed `.old-personal` and, with `dokan-shim.exe` held exclusively, removed the untouched `dokan.exe`. Running `Write-DokanFrame` in memory with 8,191 ASCII characters followed by U+1F4E6 failed strict UTF-8 conversion after the current cutoff. `Limit-DokanText` kept 8,191 units and both frame types encoded successfully. These probes exercised individual code paths. No full installer, Rust test suite, live services or benchmarks ran.
