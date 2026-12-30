# CLI and terminal maintenance review

Static review of 41 files. Verification below is proposed. No tests or benchmarks were run.

## Top findings

1. **Correct the hold warning.** CLI `commands/scoopfile.rs:174–178` says holds are never restored, yet lines 215–222 and 310–330 attempt restoration. Compute the marker once and remove the blanket warning. Keep failure diagnostics and source and architecture checks. Verify already-installed, newly installed, mismatched and failed imports against both output and stored hold state.
2. **Share cleanup execution.** CLI `commands/cleanup.rs:47–91,160–210` repeats store selection logic for the cleanup operation, counts and version formatting. Start an optional session before one operation and share the package calculations. Keep plain output streaming and interactive rows buffered. Verify named and `--all` runs, empty results, global hints and cache failure after successful package removal in both modes.
3. **Simplify cancelled fetches.** Terminal `progress/mod.rs:1109–1167,1176–1203` formats the same cached or cancelled result three times. Extract the formatter. After processing registered labels, visit all remaining uncommitted rows. The first pass already marks rows committed, making `seen` redundant. Keep dashboard ordering and detailed bar shutdown separate. Verify mixed cached, pending, unregistered and previously committed rows appear exactly once, with messages emitted outside the lock.
4. **Reuse byte formatting.** CLI `info.rs:530–543` and `commands/cache.rs:251–267` match terminal `progress/mod.rs:240–256`, already exported via `lib.rs:6–9`. Use `size_text` for both. This couples their precision intentionally. Compare 0, 1023, 1024, fractional KiB and TiB output. Leave rate and ratio precision independent.
5. **Measure dashboard redraw cost.** Terminal `progress/packages.rs:462–474` scans visible and hidden transfers for footer updates at lines 575, 677, 715 and 790. Profile high-frequency events with many hidden rows before adding state. If significant, coalesce intermediate redraws while keeping final updates immediate. Compare redraw counts, elapsed time, unknown totals, promotion and cancellation. Coalescing can delay displayed rates.

## `crates/dokan-cli/src` (29 files)

| File | Recommendation or reason to keep |
| --- | --- |
| `cli.rs` | Keep Clap derives and the explicit architecture conversion so core stays independent of CLI spelling. |
| `commands/bucket.rs` | Keep `refresh_with_output` shared between bucket refresh and quiet update. Preserve cancellation registration before blocking Git work. |
| `commands/cache.rs` | Use `size_text` (4). Keep shared-reference accounting separate from size display. |
| `commands/cleanup.rs` | Apply (2). Share the result-row conversion at lines 95–106 and 138–149 and remove the unreachable enabled branch at line 173. |
| `commands/create.rs` | Keep `publish_new` isolated so the no-overwrite guarantee can be checked without prompting. |
| `commands/discover.rs` | Replace the stdout probe at lines 299–307 with `table::stdout_output()` and a shared summary width conversion. |
| `commands/download.rs` | Share the explicit architecture or binary-target fallback at lines 39–51 with install. Preserve the unsupported-target error. |
| `commands/install.rs` | Move lines 106–118 into the shared architecture resolver. Keep global and user option construction distinct. |
| `commands/integrations.rs` | Replace both forwarding functions with Windows-gated aliases of the core resolvers at their call sites. |
| `commands/mod.rs` | Centralize `write_check_error` here, retaining the caller's borrowed stderr writer and I/O errors. |
| `commands/powershell.rs` | Keep the adapter because it adds the requested executable path to selection errors. |
| `commands/reset.rs` | Keep version parsing local. Empty suffix rejection and generation selection differ from cleanup operands. |
| `commands/scoopfile.rs` | Apply (1). Skip the store open at line 293 when `held` is empty after batch reporting. |
| `commands/self_update.rs` | Keep the exhaustive outcome match and independence from package roots. |
| `commands/shim.rs` | Use the same summary width conversion as discover at lines 151–159. Preserve redirected color suppression. |
| `commands/sources.rs` | Keep `refresh_observer` as the boundary for mapping core events to rows and Git diagnostics. |
| `commands/status.rs` | Replace lines 154–166 with the shared check diagnostic used by update. |
| `commands/update.rs` | Remove the duplicate at lines 665–677. Keep phase-specific counts for cancellation during refresh. |
| `completions/mod.rs` | Merge marker removal at lines 94–109 using a common comparison bound. Preserve first-match removal and native operands. |
| `completions/nushell.nu` | Keep byte-based cursor slicing and suffix recovery. Character offsets would misplace multibyte input. |
| `completions/nushell.rs` | Check generated extern annotations against supported completion contexts whenever Clap generation changes. Exact line matching can silently miss commands. |
| `completions/powershell.ps1` | Keep literal AST filtering, Windows quoting and concurrent stderr draining. Check the command prefilter against Nushell coverage. |
| `error.rs` | Keep broken-pipe classification limited to output errors so failed core reads remain visible. |
| `info.rs` | Use `size_text` (4). Keep architecture grouping to suppress repeated inherited values. |
| `logging.rs` | Keep filter parsing and subscriber setup here so terminal rendering remains independent of `RUST_LOG`. |
| `main.rs` | Keep completion dispatch before logging to protect machine-readable stdout. |
| `root.rs` | Keep default precedence in core and separate CLI errors for missing user and global roots. |
| `scope.rs` | Keep silent global probes separate from warning-producing reads. Preserve ACL checks on mutation. |
| `table.rs` | Expose summary width from `TableOutput`. For large tables, measure reusing a per-row output buffer instead of retaining the full rendered string at lines 68–114. |

## `crates/dokan-terminal/src` (12 files)

| File | Recommendation or reason to keep |
| --- | --- |
| `lib.rs` | Keep the narrow re-export list. `size_text` already supports both CLI callers. |
| `progress/buckets.rs` | Keep the prepared bar through attachment so the phase message survives checkout heading changes. |
| `progress/columns.rs` | Keep width tiers and Unicode truncation together with the exhaustive width invariants. |
| `progress/layout.rs` | Keep timer reservation and gauge alignment in layout so event handlers share the same width rules. |
| `progress/live.rs` | Extract the existing-row settlement steps at lines 400–405 and 445–450. Missing rows have different cancellation and completion behavior. |
| `progress/mod.rs` | Apply (3). Keep `size_text` as the common formatter (4). |
| `progress/output.rs` | Keep raw script bytes separate from wrapped diagnostic text to preserve non-UTF-8 output and authored breaks. |
| `progress/packages.rs` | Measure footer scans (5). Preserve the slowest-transfer ETA and suppression of incomplete totals. |
| `progress/rate.rs` | Keep resume baseline, stall decay and counter reset in one sampler with deterministic time inputs. |
| `progress/summary.rs` | Keep wording helpers shared by plain and styled reports. Preserve reporting-failure overrides of successful outcomes. |
| `progress/tests.rs` | Split dashboard, bucket and transcript scenarios into child modules under `tests/mod.rs`, sharing the capture terminal and progress constructors. |
| `progress/writer.rs` | Keep per-record buffering so fragmented tracing writes require one progress suspension per flush. |
