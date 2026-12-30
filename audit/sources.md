# Source maintenance review

Paths are relative to `crates/dokan-core/src`. Static review of 23 files. Verification below is proposed. No tests or benchmarks were run.

## Top findings

1. **Modern Git buckets miss the revision shortcut.** `repository.rs:70–89` selects `bucket/` when present. `catalog/persistent.rs:243–249` stores that manifest directory, but `:818–833` compares it to the checkout root. Reuse the repository directory selector before comparing. This adds a directory probe for legacy layouts and avoids the inventory walk on eligible modern hits. Verify unchanged root and nested fixtures with a scan counter. A layout change or cached errors must still force reconciliation.
2. **Search cached catalogs by name.** `repository.rs:165` linearly scans each fallback catalog. `catalog/mod.rs:116,184` already emits normalized names in `BTreeMap` order. Use `binary_search_by` and document the ordering contract. This avoids a second index but couples lookup to scan order. Compare first, middle, last and missing nested names across multiple buckets, including a flat override. Measure repeated lookups separately from initial discovery.
3. **Unify cache row reporting.** `catalog/persistent.rs:690–727` repeats diagnostics and matching for reused and parsed rows. Line 702 clones all reused fields before knowing whether they match. Remove each candidate from the owned previous-row map, retain its encoded bytes on reuse and consume either row through one reporting path. This changes removal accounting. Verify mixed reused, replaced, deleted and invalid rows, maintenance without matches, and allocation counts on a selective query.
4. **Avoid rescanning journals per workspace.** `buckets/storage.rs:239–240` settles journals before cleanup. `buckets/work.rs:40` then invokes `buckets/transaction.rs:569–590` for each staged directory. Lazily collect remaining candidate names once under the writer lease. A bounded set costs memory and must fail closed on unreadable journals. Verify locked retirement, multiple abandoned clones, malformed journals and idempotent recovery.

## File decisions

| File | Recommendation or reason to keep |
| --- | --- |
| `buckets/batch.rs` | In `publish`, compare the current record by reference and use `mem::replace` to retain rollback state only when changed. |
| `buckets/git.rs` | Share the origin fetch and cancellation error mapping between status and update. Keep update's pre-fetch upstream capture and deferred checkout cancellation explicit. |
| `buckets/mod.rs` | In `load_version` (353–398), skip consecutive identical manifest blob IDs after a definitive nonmatch. Keep counting every commit against the history limit. |
| `buckets/progress.rs` | Keep the observer throttle separate from debug logging. It handles phase transitions and checkout totals becoming known after zero. |
| `buckets/refresh.rs` | Use one `let Ok(record)` guard in the maintenance loop and drop the redundant `entry.result.is_err()` check. |
| `buckets/status.rs` | Keep the initial Git presence check and leased registry reread. Empty stores avoid opening a lock and the fetch uses current registrations. |
| `buckets/storage.rs` | Share the temporary write, sync and persist sequence with journal saving. Keep separate byte limits, JSON formats and operation-specific errors. |
| `buckets/transaction.rs` | Expose a bounded collection of pending candidate names for finding 4. Keep journal validation inside this module. |
| `buckets/transaction_tests.rs` | Keep the legacy replacement fixture. Current in-place updates cannot exercise recovery between retirement and replacement renames. |
| `buckets/work.rs` | Reuse the pending set from finding 4 only for exact owned clone names. Preserve containment checks and the shared deletion budget. |
| `catalog/metadata.rs` | At 96, 179 and 191, benchmark large binary lists before adding membership sets. Preserve first-seen order and distinct path versus alias matching. |
| `catalog/mod.rs` | Move a sole candidate out before sorting or collecting flat paths. Keep deterministic ambiguity diagnostics for collisions and name ordering for finding 2. |
| `catalog/persistent.rs` | Prioritize findings 1 and 3. Keep the header-only maintenance shortcut separate from full query checksum and identity checks. |
| `manifest/fields.rs` | Delegate `set_opt_once` (400) to `set_once` (383) with `T = Option<U>`. Check duplicate keys after explicit null through direct deserialization. |
| `manifest/mod.rs` | Keep the shared installation builder for root and architecture maps. Both route unknown values to extensions and distinguish absent keys from explicit null during parsing. |
| `manifest/remote.rs` | Keep one deadline across redirects and streaming. The incremental byte check covers missing or inaccurate content lengths. |
| `manifest/updates.rs` | Keep update fields distinct from installation fields. Hash extraction objects, optional serialization and indexed extension paths have different semantics. |
| `package.rs` | Borrow the device-name stem and use ASCII-insensitive comparisons to avoid uppercase allocation during catalog scans. Retain dotted device and numbered port exclusions. |
| `plan.rs` | Route the local string-list selector through `effective` so capability and download resolution share per-property fallback. Preserve architecture-qualified error paths. |
| `repository.rs` | Apply finding 2 only after a flat lookup misses. Preserve unavailable-bucket precedence and canonical containment checks. |
| `resolve.rs` | At 161–184, use the name index to compare the existing node's full ID for reuse or conflict. Drop `identities` and retain request caching for bare and qualified aliases. |
| `scoopfile.rs` | Replace `architecture_name` with `Architecture::as_str`. Return borrowed UTF-8 slices from `decode_json_bytes` via `Cow`, allocating only for UTF-16 conversion. |
| `version.rs` | Keep the fixed delimiter hierarchy and recursive `None` propagation. Token-equivalent spellings can stop comparison before later suffixes. |
