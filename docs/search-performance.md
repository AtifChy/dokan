# Local search measurements

Search uses a disposable per-bucket flat postcard index (`.idx`) with separate
CRC32-checked header and rows sections. JSON remains installation authority.
Core bucket mutations never implicitly index. CLI source mutations explicitly
reconcile successful sources and remove indexes on removal.

`postcard` enables only `alloc` in the core and reuses the existing `crc32fast`
dependency for integrity verification. The header stores the schema version,
bucket directory, inventory fingerprint, Git revision and counts so unchanged
revision checks never decode rows. No database engine or additional native C
toolchain is required.

## Reproduce

```powershell
cargo +stable nextest run -p dokan-core --release --test search_cache --locked --offline --run-ignored only --no-capture search_disk_benchmark
```

The ignored benchmark creates 4,096 flat manifests in an owned temporary local
bucket. Each has an opaque version, description, binary alias and 3,000 bytes of
unknown extension text. A binary-alias query matches 256 packages. It compares
restored sequential direct metadata search, first index construction, five reopened
cache searches and one existing-index search after 30 seconds idle. Existing-index
calls must parse zero manifests and match direct results. There are no timing
thresholds and no network, hooks or user bucket mutations. Debug logs separate
inventory traversal and fingerprint construction from database work.

Files were just written before measurement, so neither the direct read nor index
construction represents a controlled cold filesystem cache. Idle alone does not
force Windows to evict cache pages. This is not a comparison with the removed
Rayon implementation or proof of latency on a user's actual bucket collection.
The freshness policy still enumerates source metadata on every query, so the
inventory phase can remain a latency source even when no manifests are opened.

## Observed run (flat postcard index, `opt-level = "z"`)

On Windows x64 with Rust 1.93.0 on 2026-12-23, using the flat `.idx` index and
`regex` without `perf`/`unicode-perl`:

| Operation | Elapsed |
| --- | --- |
| Direct sequential metadata search | 302.8 ms |
| Initial index construction and search | 468.9 ms |
| Five existing-index searches | 30.6–34.6 ms |
| Existing index after 30 seconds idle | 29.7 ms |

Inventory traversal and fingerprinting took 16.4–19.3 ms on existing-index calls,
while index verification, decode and regex matching took 10.9–12.9 ms. No
manifests were parsed on those calls.

## Previous run (redb)

On Windows x64 with Rust 1.99.1 on 2026-11-01, with concurrent build activity:

| Operation | Elapsed |
| --- | --- |
| Direct sequential metadata search | 308.9 ms |
| Initial index construction and search | 509.0 ms |
| Five existing-index searches | 23.0–26.1 ms |
| Existing index after 30 seconds idle | 23.1 ms |

Inventory traversal and fingerprinting took 15.3–18.1 ms on existing-index calls,
while database work took 5.7–7.0 ms. Inventory remained the largest measured
recurring phase. No manifests were parsed on those calls. First-use index creation
was slower than one direct scan, so eager indexing after source mutations matters.
These figures describe this synthetic warm-filesystem run, not a performance
promise or a controlled reproduction of the reported 3–5 second idle delay.

## Maintenance without matches

The benchmark also calls `maintain_search_cache` on the same existing index.
With the flat postcard index on Rust 1.93.0 (2026-12-23), that call took 22.8 ms
(16.9 ms inventory, 4.7 ms index check). Previously with redb on Rust 1.99.1
(2026-11-01), it took 19.1 ms (14.4 ms inventory, 3.8 ms cache work).
Maintenance still validates all rows and returns malformed-manifest diagnostics.
