# In-place bucket sync measurements

Current refresh fetches and fast-forwards active repositories with git2. It does
not stage copies, fingerprint checkout contents or journal directory replacement.
Repository-state checks run before transfer. The working-tree clean scan runs after
it, and its cost grows with checkout size, so a bucket with a large checkout no
longer delays the transfer of the others in the same batch.

## Refresh start alignment

Measured on Windows in release mode on 2026-11-15 with four Git buckets (main,
extras, nerd-fonts, versions) on a copied root. Debug logs supplied these timings
rather than the harness used below. The copied root has stale index stat data, so
every scan re-hashes file contents. An ordinary checkout keeps valid stat data,
where a scan measured 0.1-0.5 s per bucket.

| Run | Last fetch start | Batch wall time |
| --- | ---: | ---: |
| Warm, scan before transfer | +3.6 s | not recorded |
| Stale stat data, scan before transfer | +27.0 s | not recorded |
| Warm, scan after transfer | +0.002 s | 4.7 s |
| Stale stat data, scan after transfer | +0.09 s | 38.2 s |

Fetches now start together at the beginning of the batch instead of queueing
behind earlier buckets' scans. The stale-stat rows show the trade: four concurrent
content re-hash scans can outlast the transfers they overlap, and the batch ends
with the slowest scan and checkout.
## In-place results

Measured on Windows with Rust 1.99.1 in release mode on 2026-11-01, while other
workspace checks were running. Same fixture and three-sample median method as
below. Timed work includes fetch, Git validation/checkout and registry saves,
without search-index reconciliation. Source creation and final fixture cleanup
are outside the timed region.

| Fixture | Workers | Unchanged | Changed |
| --- | ---: | ---: | ---: |
| Small files | 1 | 0.096 s | 0.319 s |
| Small files | 4 | 0.132 s | 0.128 s |
| Large object | 1 | 0.086 s | 0.202 s |
| Large object | 4 | 0.031 s | 0.086 s |

The earlier staged four-worker changed medians were 9.009 s for small files and
0.882 s for the large-object fixture. These were separate runs, not a controlled
side-by-side comparison. Network behavior and real bucket latency remain
unmeasured. Four workers is retained as policy, not established as optimal.

## Historical staged measurements

The ignored `sync_disk_benchmark` test measures the disk portion of refreshing
four managed buckets with one or four workers. Every source and root is an owned
temporary directory. No user buckets or remote services are involved.

```powershell
cargo nextest run -p dokan-core --release --test bucket_sync --locked --offline --run-ignored only --no-capture sync_disk_benchmark
```

Each configuration creates four independent clones of one local source, then
measures three unchanged batches and three batches with a new manifest commit.
The table reports median seconds. Source creation, cloning and upstream commits
are outside the timed region. Batch publication and private cleanup are included.
The small-file fixture has 500 files of 8 KiB each, with identical payloads to
emphasize filesystem entry costs. The large-object fixture has one deterministic,
incompressible 8 MiB file. Both also contain the changed manifest and Git metadata.

### Historical results

Measured on Windows with Rust 1.99.1 in release mode on 2026-10-29. The baseline
uses `6ffd126` with the same benchmark test added. The optimized run uses the
remote-check and streamed-fingerprint changes. These are warm local runs on one
development machine, without cache flushing or filesystem/antivirus controls.

| Fixture | Workers | Update | Before | After |
| --- | ---: | --- | ---: | ---: |
| Small files | 1 | Unchanged | 12.973 | 0.324 |
| Small files | 1 | Changed | 23.555 | 26.227 |
| Small files | 4 | Unchanged | 5.049 | 0.224 |
| Small files | 4 | Changed | 9.731 | 9.009 |
| Large object | 1 | Unchanged | 0.982 | 0.128 |
| Large object | 1 | Changed | 1.878 | 1.905 |
| Large object | 4 | Unchanged | 0.383 | 0.071 |
| Large object | 4 | Changed | 0.985 | 0.882 |

The unchanged path improves substantially in both fixtures. Changed-update samples
overlap and show mixed results with one worker, so these runs do not establish a
general speed improvement for changed buckets. For example, the one-worker
small-file samples ranged from 19.137–24.250 seconds before and 19.601–26.285
seconds after. The four-worker changed medians decreased in this run.

Unchanged buckets avoid staging and all full-content transaction fingerprint
passes. Metadata inventories and Git cleanliness/configuration checks still run.
Changed refreshes combine copy and hashing and reuse final active validation,
reducing separate full-content fingerprint passes from eight to six. Candidate
verification, source verification and recovery ownership checks remain intact.

These fixtures do not measure HTTPS latency, proxies, TLS or server behavior.
Changed buckets now make an extra advertisement connection before their staged
fetch. The timings do not establish a new concurrency optimum, and four remains
the existing bounded default. Tests assert work avoidance and recovery behavior,
without wall-clock thresholds.

## Diagnosing current runs

Enable debug logging to see fetch/checkout elapsed time and transfer progress.
Add/remove operations still report transaction and cleanup timings. Refresh no
longer reports remote-probe, copy, fingerprint or directory-publication phases.

```powershell
$env:RUST_LOG = "warn,dokan_core::buckets=debug"
dokan update
```

Connection waits can delay cancellation until libgit2 invokes a callback.
Source refresh still reconciles search indexes after successful Git updates,
including unchanged repositories, allowing missing or corrupt indexes to repair.
