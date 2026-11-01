# Local search measurements

Search uses a disposable per-bucket redb index with postcard rows. JSON remains
installation authority. Core bucket mutations never implicitly index. CLI source
mutations explicitly reconcile successful sources and remove indexes on removal.

redb 4.4.0 enables only `std`, and postcard 1.1.3 enables only `alloc` in the core.
They provide transactional row/revision publication and compact metadata encoding.
Rayon and its unused worker dependencies are removed. These restored dependencies
need no additional native C toolchain. Each opened bucket has an 8 MiB redb page
cache budget, separate from decoded rows and discovery allocations.

## Reproduce

```powershell
cargo +stable test -p dokan-core --release --test search_cache search_disk_benchmark --locked --offline -- --ignored --nocapture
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

## Observed run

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
On Windows with Rust 1.99.1 on 2026-11-01, that call took 19.1 ms, including
14.4 ms of inventory work and 3.8 ms of cache work. Same-run ordinary searches
took 20.4–21.1 ms. This is one warm local sample, not a general speed guarantee.
Maintenance still validates all rows and returns malformed-manifest diagnostics.
