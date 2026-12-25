# Remaining work roadmap

[`TODO.md`](TODO.md) is the source of truth for implementation status. This
document groups unfinished work into an order of attack; it does not repeat the
full checklist or claim deadlines.

## Direction

Dokan is a Windows package manager with a reusable Rust engine and a Scoop-like
command surface. Keep these boundaries as work continues:

- Keep command parsing and orchestration in `dokan-cli`; package behavior belongs
  in `dokan-core`.
- Keep parsing, inspection, validation, operation planning, and execution
  distinct. A modeled field or registered command is not runtime support.
- Preserve unknown recipe data and literal scripts/templates. Fail explicitly
  when a required feature is unsupported.
- Keep operation planning in the core API. There is no `plan` CLI command.
- Bound input, network, extraction, state, and graph work. Measure performance
  before changing concurrency or making speed claims.
- Design released-format migrations when compatibility requires them. Development
  databases may be rebuilt.

See [Architecture](ARCHITECTURE.md) for the current crate and runtime boundaries.

## Work order

### 1. Tighten the compatibility contract

Pin and test the promised Scoop command/flag surface and keep runtime support
accurate in help and documentation. Improve schema coverage with pinned upstream
data, explicit tolerant-versus-strict validation rules, and representative
valid/invalid recipes. Keep source modeling separate from execution support.

**Done when:** command and schema deviations have fixtures; help and docs match
the implemented behavior; unknown extension data remains preserved.

### 2. Complete remaining operation behavior

Use [`TODO.md`](TODO.md) to select individual gaps, such as missing command
handlers, source/config edge cases, architecture policy, remote info behavior,
and Scoopfile compatibility. Implement each operation through the core boundary
with CLI integration tests. Do not expand command syntax alone and call it done.

Global installation uses a separate self-contained root at
`%ProgramData%\dokan` (or `DOKAN_GLOBAL_ROOT`) with an already-elevated caller
and protected DACL. Keep historical package download distinct from historical
installation.

**Done when:** each newly supported behavior has core-level validation and a
CLI regression; unsupported cases fail before mutation.

### 3. Close execution and recovery gaps

Continue journaled helper dispatch, required bucket execution-asset retention,
source identity checks, and remaining recipe-template compatibility. Keep scripts
out of automatic recovery. Add fault-injection tests where they improve coverage
of filesystem, writeback, cancellation, or interrupted operations.

Document the limits around arbitrary script effects and power loss. Do not promise
whole-command rollback or uninterrupted visibility.

**Done when:** supported integrations have ownership checks, recovery behavior,
and tests at their mutation boundaries.

### 4. Measure and harden resource policies

Add representative Windows measurements for startup, lookup, transfers,
extraction, activation, memory, and dependency/build footprint. Measure segmented
downloads and bucket synchronization before changing defaults. Continue testing
cache limits, filesystem failures, TLS/proxy behavior, and recovery boundaries
with controlled fixtures.

**Done when:** policy changes have repeatable measurements and failures remain
bounded and diagnosable.

### 5. Improve release readiness

Add pull-request CI for formatting, tests, lint, and minimum compiler
compatibility. Verify the first tagged release and installer on a clean Windows
machine. Decide release versioning, changelog, signing, and self-update policy
before claiming those features.

**Done when:** release artifacts and installer have been tested from a clean
machine, and the support matrix matches released behavior.

## Decisions

Make these choices as the related work begins, using tests and Windows behavior
as evidence:

| Decision | Evidence needed |
| --- | --- |
| Strict schema checks versus tolerant recipe reading | Pinned schema, real recipes, extension-preservation policy |
| Global root and elevation policy | Resolved: `%ProgramData%\dokan` (`DOKAN_GLOBAL_ROOT`), already-elevated caller, protected root DACL, own cache, user buckets |
| Architecture detection and fallback | Supported Windows targets and explicit request semantics |
| Additional source and filename forms | Scoop behavior, filesystem safety, and collision tests |
| Cache quota and freshness policy | Real usage, bounded storage, and provenance requirements |
| Released-state migrations | Actual compatibility need after release |
| Release signing and self-update | Distribution and ownership model |

No decision here authorizes publishing, changing user package roots, or discarding
user data.
