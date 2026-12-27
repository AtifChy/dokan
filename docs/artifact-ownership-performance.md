# Owned artifact publication and staging

Internal install inputs retain the file that was verified and bind it to the
expected digest or explicit unverified policy. Windows handles exclude concurrent
writers. Published download writers remain alive behind shared guards while
independent readers are used. File identity is checked before reusing a guard.
The operation's artifact cap bounds retained handles and guard registry entries.
Other platforms retain the existing private-directory and stable-input contract.

Same-filesystem no-overwrite publication moves the owned temporary file into the
cache. Cross-filesystem publication uses one verified streamed copy. Errors retain
the original download for staging. Existing winners are verified before reuse.
Public borrowed publication and arbitrary File-based staging keep their original
verification passes. No installation-state or cache format changes are required.

## Verification and copy accounting

For an eligible N-byte fresh download published on the same filesystem, transfer
verification processes N bytes. Publication copies and hashes zero payload bytes,
and owned staging hashes zero input bytes. Extraction still reads the payload.
A cached input is hashed once at lookup, then staging reuses its proof. A forced
cross-filesystem publication copies and hashes N additional bytes. Debug events
report these publication counts and the bytes reused by owned staging.

## Local release measurement

```powershell
cargo +stable nextest run -p dokan-core --release --lib --locked --offline --run-ignored only --no-capture cache::owned_tests::owned_publication_benchmark
```

On Windows x64 with Rust 1.99.1 on 2026-11-01, publication of one verified 16 MiB
artifact took 10.95 ms by move and 60.67 ms using the forced cross-filesystem copy
path. The move copied zero payload bytes. The copy streamed and verified 16 MiB.
Fixture generation and initial verification are outside the timed interval.
These are single warm local samples with concurrent build activity, not a
controlled throughput comparison or an end-to-end installation speed claim.

Regressions cover winner races, corrupt/over-budget inputs through the public
suite, cross-filesystem fallback, cache failure, changed proof/length, explicit
unverified policy, cancellation, cleanup, Windows write exclusion and replacing a
cache entry while an old ownership guard remains alive.
