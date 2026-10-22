# Architecture

## Current implementation

```mermaid
flowchart LR
    Args[Command-line arguments] --> CLI[dokan-cli: Clap]
    CLI --> Inspect[inspect handler]
    Inspect --> Loader[dokan-core: LoadedManifest]
    File[Local JSON file] --> Loader
    Loader --> Source[Typed Manifest and original JSON values]
    Source --> Report[ManifestInfo schema 2]
    Report --> Output[CLI text or JSON output]
    Request[Core API: package requests and registered buckets] --> Repository[LocalRepository]
    Repository --> Loader
    Repository --> Graph[ResolvedGraph: dependencies first]
    Graph --> Plan[Borrowed architecture-specific previews]
```

The workspace contains two crates. `dokan-core` provides local bucket lookup,
explicit dependency resolution, and partial installation previews. It has no
network, database, async runtime, process execution, or installation subsystem.
`dokan-cli` dispatches only inspect plus generated help/version; other declared
commands return an unimplemented-operation error.

| File/module | Responsibility |
| --- | --- |
| `crates/dokan-core/src/manifest.rs` | Bounded loading, root/architecture model, partial validation, normalized reports |
| `crates/dokan-core/src/manifest/fields.rs` | Scalar/list entries, licenses, installers, shortcuts, modules, extensions |
| `crates/dokan-core/src/manifest/updates.rs` | Checkver/autoupdate/hash-source recipe data |
| `crates/dokan-core/src/package.rs` | Validated requests and canonical bucket/package identities |
| `crates/dokan-core/src/repository.rs` | Explicit local buckets, source lookup, owned loaded/resolved packages |
| `crates/dokan-core/src/resolve.rs` | Bounded iterative dependency traversal, cycles/conflicts, source-aware previews |
| `crates/dokan-core/src/plan.rs` | Original URLs, parsed sources/digests, filename conflicts, extraction settings, capabilities |
| `crates/dokan-core/src/digest.rs` | Algorithm-specific expected digest arrays, hex decoding, canonical display/serialization |
| `crates/dokan-core/src/verification.rs` | Verification requirements, operation policy, and explicit bypass reasons |
| `crates/dokan-core/src/download_source.rs` | HTTP(S) URL parsing, rename fragments, percent-decoded local basenames, Windows name policy |
| `crates/dokan-core/src/error.rs` | Typed loading, validation, source, graph, and planning errors |
| `crates/dokan-cli/src/cli.rs` | Typed argument tree, architecture spelling/aliases, generated help |
| `crates/dokan-cli/src/inspection.rs` | Text/JSON serialization to locked stdout |
| `crates/dokan-cli/src/main.rs` | Dispatch and exit handling |
| `crates/dokan-cli/src/error.rs` | CLI output/core errors and broken-pipe classification |

## Source model and reports

`LoadedManifest` retains both the original JSON values and an owned typed model.
`manifest()` exposes the latter for engine use. `info()` builds a normalized,
owned summary; the executor should not be built by reparsing that summary.

The parser represents the named fields of the pinned Scoop schema, but only
implements some constraints. Unknown fields remain available through extension
maps and original JSON. Cookie/environment maps are currently string-valued.
Schema metadata/comments are source data and need not appear in a summary.

For inspection, architecture overrides fall back to root values per property.
Objects such as installer and environment maps replace complete properties.
This is not host-architecture detection or package eligibility selection.
Script and template values remain literal. Binary, shortcut, and persistence
positions are normalized after shape checks. JSON report schema 2 uses
`downloads`, `installation`, and `unknown_fields`; it is separate from the Scoop
input schema and is not an executable plan format.

## Intended engine pipeline

```mermaid
flowchart LR
    Request[Package request and configuration] --> Sources[Source lookup]
    Sources --> Graph[Dependency resolution]
    Graph --> Plan[Internal typed operation plan]
    Plan --> Transfer[Download and verify]
    Transfer --> Stage[Private extraction staging]
    Stage --> Activate[Journaled activation and state]
    Activate --> Integrate[Shims, environment, persistence, supported hooks]
```

Local source lookup, explicit dependency resolution, and partial planning exist.
Transfer, staging, activation, and integration remain planned. Ordering is refined by lifecycle requirements;
in particular, scripts/integration must be represented in the plan rather than
bolted on after activation. Full Scoop hook ordering needs compatibility tests.

Use operation-local source caches and deterministic dependency order. Keep
package identity/source revision separate from display metadata. Plans should
record supported/unsupported actions and the state/source observations they rely
on. Revalidate those observations before changing active state.

Current lookup tries registered buckets in order, or only the explicitly named
bucket. It supports flat manifests in a modern `bucket/` directory or a legacy
root. Resolution loads each identity once per operation, preserves dependency
order, and rejects cycles or conflicting bucket sources for one install name.
Default limits are 1,024 unique packages and 16,384 dependency edges.

`ResolvedGraph` owns manifests; its plans borrow strings and retain bucket IDs
and source paths. Planning takes an explicit architecture, falls back per property
to root fields, and never silently chooses another CPU branch. When checking
ordinary versions, supplied hashes must match URL count; absent hashes remain
explicit. Nightly/skip policies bypass hash interpretation and count checks.
Extraction slots are retained for archive order; filenames are resolved, while
archive classification is deferred.

Each artifact retains its borrowed recipe URL and owns a `DownloadSource` with
a fragment-free parsed request URL and validated basename. URL/percent decoding
uses `url` and `percent-encoding`; names are decoded once and compared by ASCII
case within one package. Source errors retain field/index/package context. The
initial policy permits HTTP(S), excludes embedded URL credentials, and accepts
ASCII basenames of 1–255 bytes. Unicode filename comparison and broader source
support remain pending. No filesystem safety or no-overwrite guarantee is implied
by name validation; staging must enforce those at file creation.

Plan report schema 3 retains structured source data and replaces optional hashes
with verification requirements; inspection remains schema 2 with its existing
shape. The two reports have independent contracts. URL parsing
adds IDNA/ICU dependencies to the lockfile; it adds no network client or runtime.

Checked artifact hashes are owned `ExpectedDigest` values with fixed-size arrays.
The planner validates effective digest syntax/length after count checks and wraps
`DigestParseError` with field/index context. Hex conversion uses the `hex` crate;
its error remains available in the source chain. Source/inspection strings remain
literal, while required expected digests serialize as canonical prefixed hex
strings. Parsing expected bytes is separate from future file hashing and
verification.

`VerificationPolicy::Check` is the default for `plan()` and graph `plans()`.
The explicit `*_with_policy()` APIs accept `Check` or operation-wide `Skip`.
`ArtifactVerification::Verify` owns the expected digest and describes intent;
it never claims that verification succeeded. `Unverified` records `MissingHash`,
`Nightly`, or `ExplicitSkip`. Skip takes precedence over the other bypass reasons;
nightly matching is exact and ASCII case-insensitive. Each dependency's own
version determines its nightly behavior, so a nightly root does not bypass checks
for stable dependencies. Skip/nightly preserve source and extraction validation.
These APIs add no dependencies, file reads, or CLI execution wiring.

Required capability markers identify shims, hooks, installers, and other future
integration work. They are not concrete actions or a claim of execution support.
Unknown extensions remain diagnostic data. State observations, source revision
tracking, digest verification, and executable action planning remain pending.

Transfer and extraction are bounded parallel work; activation has one writer and
short lock/transaction scopes. A database transaction cannot atomically commit
filesystem, environment, registry, and external hook changes. Journal intent and
define recovery boundaries. Search/catalog data is rebuildable; installed state
and operation journals are durable records.

The state format, catalog backend, root layout, HTTP/TLS/runtime choices, and
PowerShell adapter are not implemented decisions disguised as existing code.
Their decision points and acceptance criteria live in PLAN.md.

## Current evidence and limits

The Windows checkout has 90 passing tests (2026-10-22): 87 core integration tests,
one binary inspection test, and two CLI error unit tests. These cover parsing,
local lookup, dependency graphs, digests, download names, verification policy,
and partial plans, without installing packages.
The JSON broken-pipe branch needs a direct
regression despite the existing general error test name.

There is no CI or measured performance baseline yet. Core strict lint passes;
workspace strict lint is blocked by two unused CLI error variants. The existing
named-field test checks an authored fixture/list against a documented upstream
revision; it does not automatically discover changes to upstream schema.json.
