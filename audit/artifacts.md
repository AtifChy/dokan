# Artifact maintenance review

Static review of 26 files under `crates/dokan-core/src/`. Verification below is proposed. No tests or benchmarks were run.

## Top findings

1. **Keep the verified cache index readable after updates.** `cache/mod.rs:1236–1239` checks both key and per-key reference counts on read. The writer at `1253–1260` checks only serialized bytes, so `799–805` can publish a compact index that the next read rejects. Check both counts before replacement and skip serialization, sync and replacement for an existing reference. A full count check costs a scan on changed writes. Verify the exact limit and one over for each count, preservation of the prior index on rejection, and no write for repeated usage.
2. **Retain the verified file identity across publication.** `cache/mod.rs:417–421` reopens the destination after a successful move and swaps the reader into the verified owner. Reuse the identity check at `315` before the swap. This adds a handle comparison but keeps the original reader if the destination changed. Use the existing publication callback to substitute a different same-length file after the move. Verify the replacement never inherits the proof and ordinary publication still avoids rehashing.
3. **Avoid scanning all files for every MSI medium.** `staging/msi.rs:203–250` sorts media but scans every file for each interval. Sort files by sequence once and advance a cursor through each `(previous, last]` interval. This adds sorting for single-medium packages and may change loose-file order. Verify unordered file rows, equal sequences, empty intervals, sequence zero and uncovered files. Compare record visits on one versus many media.
4. **Use one bounded entry copier.** `staging/mod.rs:873–992` repeats file, indexed and ZIP dispatch. `staging/output.rs:59–161` repeats the read loop. Accept `&mut impl Write` and pass a file or a preallocated `Vec<u8>` from the small-file branch. Keep the queue and duplicate handling outside the copier. Generic sinks add monomorphizations. Verify identical bytes, counts and errors at 31/32 files and around 1 MiB, including short and oversized entries, cancellation and duplicates.

## File inventory

| File | Recommendation or keep reason |
|---|---|
| `cache/mod.rs` | Apply findings 1–2. Share bounded JSON reads and atomic replacement across both indexes while preserving their distinct record validation. |
| `cache/owned_tests.rs` | Extend the injected publication race fixtures to cover replacement after success as well as `AlreadyExists`. |
| `cache/storage.rs` | Use its `is_link` for the index lock too. Remove the identical platform check at `cache/mod.rs:1197`. |
| `download/mod.rs` | Replace the empty-filename `cache_copy` constructor with a private cache copy helper borrowing a path and verification outcome. |
| `download/progress.rs` | At line 99 distinguish size limits and read failures from digest mismatches using short, path-free messages. |
| `download/scheduler.rs` | Keep one host accounting loop for redirects, ranges and fallback. Finalization needs a worker slot without a host charge. |
| `download/segments.rs` | Keep the ordered verification pass after disjoint writes. Preserve cancellation between buffers and exact assembled length before digest finalization. |
| `download/transfer.rs` | Reuse the range parser’s decimal helper for full-response `Content-Length` to align handling of leading plus signs. |
| `staging/burn.rs` | Collect payload fields during the namespace attribute walk. Retain normalization errors and separate UX and attached ID scopes. |
| `staging/cabinet.rs` | Replace the two optional mapping arguments with one enum for raw, MSI and Burn names. Only MSI supplies expected member sizes. |
| `staging/envelope.rs` | Keep the bounded central-header walk before ZIP library allocation. It checks variable fields against the actual directory extent. |
| `staging/format.rs` | Replace the single-element `.rar` iterator with `ends_with`. Keep compound TAR suffixes ahead of stream suffixes. |
| `staging/inno.rs` | Borrow the streaming destination directly for `map_code_root` to avoid copying it before the mapper creates its own string. |
| `staging/mod.rs` | Apply finding 4. Build the cloned handles and filenames at lines 652–660 only when the plan includes MSI, their sole consumer. |
| `staging/msi.rs` | Apply finding 3. Build the ID-to-path map only for cabinet media, since loose files go straight to the sink. |
| `staging/native.rs` | Keep raw TAR inspection before interpreted iteration to bound extension allocations and reject conflicting PAX sizes. |
| `staging/output.rs` | Apply finding 4. Separately, compare equal byte spans in `files_equal` even when readers return different short-read lengths at lines 43–44. |
| `staging/path.rs` | Measure equal-length Unicode siblings before changing the linear bucket search. Existing large-tree coverage mostly inserts ASCII names. |
| `staging/pe.rs` | Keep absolute seeks in `RangeReader`. Cloned handles share a cursor while each bounded reader tracks its own position. |
| `staging/selection.rs` | Reuse validated selected components when `extract_to` is empty. Keep composed length and depth checks when a prefix is added. |
| `staging/seven_zip.rs` | Share the exact-size spool loop with `cabinet::Sink::push` while keeping directory records, upfront entry charges and callback error recovery local. |
| `digest.rs` | Keep fixed arrays and direct hex decoding. Reuse `DigestAlgorithm::byte_len` in cache key validation while still requiring canonical lowercase names. |
| `download_source.rs` | Share the Windows device-stem predicate with staging. Retain the download-only ASCII restriction and encoded length cap. |
| `owned_artifact.rs` | Reuse `same_file` for finding 2. Keep platform-specific identity and sharing rules isolated here. |
| `stream_verification.rs` | Keep the extra-byte EOF probe and latched limit error so a rejected chunk cannot be followed by successful finalization. |
| `verification.rs` | Keep `bypass_reason` shared with count validation so explicit skip and nightly precedence remain consistent before digest parsing. |
