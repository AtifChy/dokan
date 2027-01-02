# Process-crash recovery

dokan recovers owned filesystem work after abrupt process termination. This
contract assumes a private, stable root and a functioning local filesystem.
It does not guarantee persistence after power loss or storage failure, atomic
visibility to concurrent readers throughout directory swaps, or rollback of
arbitrary external script effects. Recovery never downloads, invokes Git hooks
or reruns recipe scripts.

## Bucket transactions

Atomic replacement of `state/buckets.json` commits managed bucket add, refresh
and removal. Schema-1 journals in `state/buckets/transactions` record the previous
and selected registration, ordering, candidate identity and checkout fingerprints.
The bucket writer lock lives at `state/buckets/buckets.lock`.
Recoverable retired checkouts live beside these journals. Referenced candidates
remain protected from disposable `temp/buckets` cleanup.

Before commit, recovery restores the previous checkout and registration. After
commit, it keeps the selected checkout and removes private retired data. A crash
between registry replacement and the next journal write is resolved by comparing
the registry with the before/after registration. Rollback and cleanup have their
own persisted phases, so another crash during recovery can be retried.

Bucket mutations recover under their writer lease before starting new work.
Core callers can explicitly call `BucketStore::recover()`. Its boolean indicates
that a transaction or abandoned temporary work was successfully recovered.
Bucket reads do not recover. They return a recovery error while checkout
publication is unresolved. Committed private cleanup does not block reads.
Locked cleanup warns and is retried by later mutations or explicit recovery.
Another mutation of that bucket waits for cleanup to succeed, while unrelated
bucket mutations can continue. A successful commit remains successful even if
private cleanup must be retried.

Refresh workers first query advertised origin refs. Clean checkouts whose actual
HEAD and registration metadata match the unambiguously mapped upstream can finish
without copying or fingerprinting. The coordinator rechecks cleanliness, HEAD and
tracking configuration after the query. Metadata-only inventories still reject
links and enforce workspace budgets. Unsupported mappings and metadata repairs
fall back to staging.

Changed refreshes copy complete checkouts, including their Git metadata, into
private directories. Copies use independent files and preserve shallow history.
Links, alternate object stores and redirected repositories are rejected. Fetch
and checkout change only the private candidate. Before publication, the
coordinator fingerprints the candidate, rechecks the original fingerprint and
reuses that final active validation in the journal. Preparation hashes bytes while
copying and independently verifies both candidate and source. Recovery retains
all ownership checks and preserves conflicting edits.
No-op refreshes keep the active checkout. Batch result and registration ordering
remain stable, and one failed source does not discard independent successes.

`BucketLimits` bounds workspace bytes, entries and depth. Defaults are 1 GiB,
1,100,000 entries and depth 64 per checkout. Entry and depth limits also have hard
ceilings at those values. These bounds include Git metadata, in addition to
existing transfer and recipe-tree budgets. Each active worker needs room for
its checkout copy, and publication briefly retains the displaced checkout.
Copies and fingerprinting add disk I/O. The
[local benchmark](bucket-sync-performance.md) measures this cost separately from
HTTPS latency. Phase timings are available through debug logging.

Recovery rejects corrupt journals, registration conflicts and changed checkouts
without deleting unresolved data. Search indexes remain derived data and are
maintained through the existing explicit cache APIs.

## Installation workspaces

Schema-1 claims and separate lock files in `state/install/workspaces` protect
operation directories under `temp/install` and preparations under
`state/install/transactions`. Claims are published before payload writes.
Install locks live in `state/install/locks` (`state.lock` and `operation.lock`).
Recovery journals live together under `state/install/journals` (`activations/`,
`removals/`, `updates/`, `retirements/`, and `shim-switch.json`).
Independent leases stay held during downloads, staging and preparation, including
before activation acquires the installation operation lease.

Preparation hands ownership to the existing install/update journal while the
operation and writer leases protect the transition. Recovery settles those
journals first, then attempts workspace leases without waiting. Live work is
skipped. Abandoned claimed directories are validated and removed with bounded
traversal that rejects links and reparse points. Cleanup intent remains outside
the directory, allowing partial deletion to be retried.

`InstallStore::recover()` and the existing installation recovery entrypoints
perform this cleanup. Installed-state reads retain their existing recovery
behavior. The sweep does not select arbitrary generations for deletion and
preserves active/retained generations, saved data and journal-owned rollback
copies. Standalone download and staging callers still own their temporary roots.

## Legacy and unresolved data

Nonempty legacy work without sufficient ownership evidence is preserved.
Recognized empty installation reservations can be reclaimed. Older development
`state/bucket-removals` and `.add-*` directories under `buckets` are not adopted
or removed automatically. Existing mismatches without a journal may require
manual reconciliation. Development formats have no released migration contract.

Explicit package cleanup selects only validated inactive generations and writes
the same durable retirement intent used after updates. Recovery can finish that
selected deletion, but never chooses generations merely because they are not
active.

If ownership validation fails, retain the affected data and journal while
investigating the reported path. Do not delete an active generation, persistence
directory or registration to make recovery appear successful. Power-loss
durability, root-wide reset and cache age/quota policies remain future work.

## Dokan self-update

`dokan self-update` checks the running installation and downloads a verified
release before replacing files in `bin`. Windows can keep the old executable
open until the command exits. The next self-update removes the recorded backups
after checking their hashes. `--check` never changes files.

To clean up or recover offline, run `dokan self-update --recover` from the
affected installation. A complete set of new binaries and metadata is kept.
An interrupted replacement restores the previous set. If the process stopped
between renaming the old CLI and publishing the new one, `dokan.exe` can be
missing. In that case, open PowerShell in the affected `bin` directory and run:

```powershell
.\.dokan-self-update-old.exe self-update --recover
```

The bootstrap installer refuses to overwrite a pending self-update journal.
If recovery reports a mismatch, preserve `.dokan-self-update.json` and the
backups for inspection. A crash can also leave a `.self-update-stage-*`
directory. Recovery does not need or automatically delete these directories.
This protocol handles process interruption without guaranteeing power-loss
durability or atomic visibility of all three files.
