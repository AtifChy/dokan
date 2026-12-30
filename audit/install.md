# Install maintenance review

Paths are relative to `crates/dokan-core/src/install/`. Static review of 27 files. Verification below is proposed. No tests or benchmarks were run.

## Top findings

1. **Bind held packages once.** `update/resolve.rs:76–115` appends a node and overwrites the name index before the reuse check at `116` and package limit at `155–160`. Two roots sharing a held dependency can therefore expand it twice. Reuse the index and check capacity before new insertion. Keep held packages independent of fresh repository reads. This can change reported counts and when limits fail. Verify duplicate roots, a diamond with a held leaf, conflicting bucket requests in both orders and a limit one below the unique package count.
2. **Reuse graph reachability until failures change.** `engine.rs:994–1002,1053,1265` recomputes `needed` per eligible package. `graph.rs:118–138` allocates and walks a closure per root each time. Cache the mask locally and invalidate it when a failure bit changes. This retains one extra mask and adds invalidation logic. Compare masks and blocker names with the current traversal after each simulated failure, then measure successful batches with many shared roots.
3. **Reuse one locked inventory for removal.** `state.rs:2019–2038,3160–3174` lists packages for dependents and again for shim providers. Pass a borrowed inventory to both checks and share provider filtering with `3011–3024`. The inventory lives longer, so confine reuse to one writer lock and preserve pending-update checks and error order. Verify inventory reads for shim-bearing packages, pending dependents, foreign aliases and batch refresh after hooks.

## File review

| File | Recommendation or reason to keep |
|---|---|
| `acl.rs` | Keep token, SID and ACL ownership local. Windows handles and allocated security descriptors require different cleanup. |
| `cookies.rs` | Append validated pairs to one string and check the 16 KiB budget before each append, including separators. Preserve sensitive header marking. |
| `current.rs` | Extract temporary cleanup, platform link creation and rename from lines 99–108 and 131–140. Keep previous-target validation in `replace`. |
| `custom_shims.rs` | Keep pending add/remove recovery separate from package publication. The custom registry records intent before either file changes. |
| `engine.rs` | Share cache reference construction and nonfatal ownership notices at 800–813 and 967–981. Keep cache eviction and staging fallback separate. |
| `environment.rs` | Keep raw registry values and PATH entry ownership distinct. Conditional undo must preserve registry type and later user edits. |
| `fs.rs` | Keep merge preflight separate from copying. A collision late in traversal must leave earlier entries untouched. |
| `graph.rs` | In `needed`, stop walking a root at its first failed member. Its entire closure is discarded even if another root needs some members. |
| `integrations/mod.rs` | Share the Windows device-stem predicate at 215–226 with `persist.rs`. Keep integration-specific control character and current-directory rules local. |
| `integrations/windows.rs` | Keep COM initialization and saving together. Only successful initialization requires balancing, including when saving fails. |
| `lifecycle.rs` | Extract the repeated session run, PowerShell error conversion and manifest return at 512, 750 and 774. Leave phase validation to callers. |
| `mod.rs` | Keep hook archive staging behind the existing helper so cancellation and destination checks precede payload merging. |
| `persist.rs` | Reuse the device-stem predicate at 49–54 while retaining trailing separator normalization and persistence-specific errors. |
| `progress.rs` | Keep borrowed event payloads. Observers can inspect settled results without copying package records or hook output. |
| `shim_query.rs` | Keep separate single-name probes and bulk PATH indexing. The former avoids directory scans and the latter amortizes them. |
| `shim_wrappers.rs` | Keep Windows argument parsing separate from PowerShell literal escaping. Preserve the UTF-8 BOM for Windows PowerShell 5.1. |
| `shims.rs` | Share the alternate-provider search at 999–1011 and 1047–1059. Only rollback accepts partial publication of the package being removed. |
| `state.rs` | Share locked removal checks as above. Keep script admission, direct removal and purge journal boundaries explicit. |
| `state_tests.rs` | Extract the common takeover manifest and setup beginning at 701, 747 and 790. Leave each mutation and failure checkpoint visible. |
| `uninstall.rs` | Keep sequential processing under the batch lease. Later removals depend on refreshed ownership and dependency information. |
| `update/check.rs` | Keep candidate version comparison independent of source loading so nightly transitions and unavailable sources remain distinguishable. |
| `update/lifecycle.rs` | Reuse the session helper at 109, 133 and 213. Keep transaction hook markers around each call and retain separate old and new sessions. |
| `update/mod.rs` | Keep separate replacement, new dependency and unchanged counts. Request failures and unique package outcomes have different denominators. |
| `update/resolve.rs` | Consolidate held-node construction and enforce one node per name as above. Borrow the installed record until a new node needs ownership. |
| `update/state.rs` | Extract the repeated transaction setup at 1348–1374 and 1467–1493 into a test fixture. Keep interrupted publication and rollback assertions local. |
| `work.rs` | Keep claims outside disposable trees. Recovery needs the lease and ownership evidence even after partial deletion. |
| `work_tests.rs` | Keep the child-process fixtures. In-process drops cannot model abrupt lease release while a workspace survives. |
