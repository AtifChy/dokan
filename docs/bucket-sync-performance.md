# Local bucket sync measurements

The ignored `sync_disk_benchmark` test measures the disk portion of refreshing
four managed buckets with one or four workers. Every source and root is an owned
temporary directory. No user buckets or remote services are involved.

```powershell
cargo test -p dokan-core --release --test bucket_sync sync_disk_benchmark --locked --offline -- --ignored --nocapture
```

Each configuration creates four independent clones of one local source, then
measures three unchanged batches and three batches with a new manifest commit.
The table reports median seconds. Source creation, cloning and upstream commits
are outside the timed region. Batch publication and private cleanup are included.
The small-file fixture has 500 files of 8 KiB each, with identical payloads to
emphasize filesystem entry costs. The large-object fixture has one deterministic,
incompressible 8 MiB file. Both also contain the changed manifest and Git metadata.

## Results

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

## Diagnosing real runs

Enable debug logging to distinguish remote checking, preparation, fetch/checkout,
publication and cleanup. Events include `elapsed_ms` and bucket context, with
entry/byte/reference counts where applicable. Fingerprint timings include their
metadata inventory. Preparation includes copying and both verification reads.
Publication excludes subsequent settlement and cleanup, which have separate events.

```powershell
$env:RUST_LOG = "warn,dokan_core::buckets=debug"
dokan update
```

Connection waits can still delay cancellation until libgit2 invokes a callback.
Source refresh continues with explicit search-cache reconciliation even when the
Git revision is unchanged, allowing missing or corrupt indexes to be repaired.
