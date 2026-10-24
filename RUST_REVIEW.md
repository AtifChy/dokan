# Rust skills review

Reviewed the active checkout on 2026-10-24 against `rust-best-practices`,
`rust-patterns`, `rust-async-patterns` and `rust-testing`. Repository requirements
take precedence over illustrative skill examples. This covers the two crates and
their ownership/error/async boundaries, without a coverage or speed claim.

## Findings implemented

| Area | Change and evidence |
| --- | --- |
| Real callers | Core portable installation/recovery and user-applied CLI bucket/discovery/portable adapters are active, with binary tests. |
| Captured recipes | Consume `LoadedPackage::into_parts()` and move its recipe into `install_loaded`. A regression changes the source file after loading and proves execution uses the captured recipe. |
| Artifact ownership | One installer `Input` enum owns a cached reader or completed download. Consume cached handles directly and retain download cleanup guards through staging. Cache errors preserve usable downloads. |
| Repeated work | Construct one cache-publication plan per package rather than per artifact. Avoid whole-manifest clones and serialization/reparsing to drive execution. |
| Cache controls | Derive the checked key together with the bypass decision. Private checked lookup receives that key, removing repeated derivation and two assertions. |
| Verifier state | Pair the expected digest and concrete hasher in `Check::Digest`, or retain an explicit bypass reason. Remove optional-hasher and checked-length assertions. Existing digest/streaming regressions remain green. |
| Errors | Keep concrete thiserror errors and source chains. New installation code has no unwrap/expect outside tests. Partial failure survives closed stdout. |
| Async boundaries | Transfer I/O stays async. Recipe/cache/hash/staging/sync/state work uses bounded, awaited blocking phases. Activation locks are never held across awaits. The CLI constructs a runtime only for installation. |
| Cancellation | Signal the existing token on Ctrl-C and await owned work. Once intent is journaled, settle the coherent mutation rather than cancel halfway. |
| State safety | Bound metadata/tree work, reject existing reparse points and foreign installation directories, and publish records with payload. Test journal recovery after process interruption. |
| Testing | Use temporary owned roots, local repositories, inert loopback payloads, deterministic gates and deliberate child-process exits. No application or recipe hook runs. |
| Dependencies | Core uses tracing macros and bytesize for enabled diagnostic formatting. bytesize adds no transitive dependencies or optional features and supports Rust 1.85. CLI owns formatting/filtering and enables Tokio signal support. Test dependencies provide local Git/ZIP/HTTP fixtures. Cargo.lock records the additions. |
| Storage names | Module-local constants define file/directory names, database extensions and temporary prefixes without changing on-disk layout. |
| Diagnostics | Core tracing macros preserve async/scoped blocking context. CLI owns the subscriber and environment policy. Git transfer/checkout counters are throttled, with phase boundaries and local callback/privacy regressions. |

The redundant global request counter was removed before this change.
`max_active_files` is the global active-file limit. Per-host limits, total byte
budgets, expansion limits and state-tree limits cover different resources and
remain separate.

## Decisions retained

- Transfer, cache-copy and staging verification protect separate public API
  inputs. An old verified flag cannot establish current file integrity. Removing
  those passes needs a stronger ownership/stability contract and measurements.
- The concrete streaming hasher stays inline. Its large enum variant has a
  documented `#[expect]` to avoid allocating per verified artifact. Captured
  source manifests are boxed at the mixed input queue because they are much
  larger than a path. Neither choice establishes a measured speed improvement.
- The cache-publisher test must collect spawned handles before joining them.
  Clippy's lazy-iterator suggestion would deadlock the first worker at its
  two-worker barrier. Its expectation documents that requirement. Staging's
  explicit budget parameters also use documented expectations.
- Existing scheduler and graph assertions express private construction
  invariants. They do not replace external-input validation. This pass does not
  add a generic error/state framework to rewrite those modules.
- Keep typed CLI errors despite optional anyhow examples in the skills. Keep
  concrete modules/enums rather than adding traits, mock libraries or generic
  type-state builders without a real substitution boundary.
- Shared cache file leases deliberately preserve resource ownership through a
  transfer batch. Short exclusive activation locks stay inside blocking phases.
  No blocking mutex guard is held across network awaits.

## Validation and limits

```powershell
cargo fmt --all --check
cargo +1.90.0 test --workspace --all-features --locked --offline
cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings -W clippy::redundant_clone -W clippy::needless_collect
```

The active Windows x64 workspace passes **261 tests**, including 9 installation
engine workflows, 13 state/recovery tests, 9 discovery and 4 portable CLI
workflows, 3 core diagnostic context/privacy tests, 2 CLI logging tests and Git
throttling/shallow-safety unit tests. Existing manifest, graph, digest, transfer, cache and ZIP suites remain
included. Formatting and the Clippy command above pass.

General Scoop installation remains pending. The first executor rejects
dependencies and required hooks/shims/persistence/environment/shortcuts/modules/
installers. Current-version links, upgrades/reset, global installation, source
revision reconciliation and state migrations remain pending.

Journal recovery covers process interruption at recorded boundaries. Power-loss
durability and orphan work/preparation cleanup without committed intent remain
pending. Private roots must stay stable against concurrent hostile edits. CI,
coverage percentages, live HTTPS/proxy behavior and release performance remain
unmeasured. See [TODO.md](TODO.md) for completion status.

New HTTPS bucket clones request depth 1. Local-file clones retain full history.
A manual smart HTTP fixture verified one initial commit, four commits after
three upstream changes, no-op refreshes, and preservation of dirty/local/rewritten
history and registry revisions. That isolated reference allowed loopback HTTP
solely to exercise Git's real HTTP backend. Production HTTPS policy remains
unchanged. No live TLS/proxy or throughput benchmark is claimed.
