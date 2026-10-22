# Contributing

Read [ARCHITECTURE.md](ARCHITECTURE.md) for crate boundaries, [TODO.md](TODO.md)
for status, and [PLAN.md](PLAN.md) for sequencing. Repository agent guidance is
in [AGENTS.md](AGENTS.md).

## Development environment

The workspace declares Rust 1.85 or newer with edition 2024. Windows is the
primary runtime target. The minimum compiler and additional targets still need
CI verification; a declared minimum alone does not prove dependency compatibility.

Use the committed lockfile. The commands below assume dependencies are already
cached. An initial dependency fetch requires network access; do not remove
`--locked` merely to make an unexpected dependency change pass.

```powershell
cargo fmt --all --check
cargo test --workspace --locked --offline
cargo clippy -p dokan-core --all-targets --locked --offline -- -D warnings
cargo clippy --workspace --all-targets --locked --offline
```

The current checkout has 90 passing tests on Windows (2026-10-22), including
local sources, dependency graphs, digests, download filenames, verification
policy, and partial plans.
Workspace Clippy reports unused
`UrlResolutionNotImplemented` and `BucketResolutionNotImplemented` variants in
the CLI. Keep that debt visible; do not describe workspace strict lint as passing
or suppress warnings broadly. Make workspace `-D warnings` a required check once
the baseline warning debt is resolved.

## Choosing checks

- Parser/model change: run the affected manifest/entry/schema tests and core lint;
  run broader checks when public types or CLI consumers change.
- CLI behavior change: run binary integration tests and relevant parser tests.
- Future transfer/extraction/state change: test failure, cancellation, and recovery
  at the affected boundary using controlled temporary data.
- Documentation-only change: verify local links, commands, and status statements.
  Rust compilation/tests are unnecessary unless executable examples or code change.

Prefer observable behavior assertions over tests that repeat implementation
details. Preserve exact argument/script/template strings. Default tests must not
install applications, run manifest hooks, contact real remote services, or modify
existing Scoop installations.

## Changes and documentation

- Keep CLI parsing/output separate from engine behavior.
- Preserve the promised Scoop command/flag surface. Track syntax and execution
  separately; generated help does not establish runtime support.
- Explain new dependency features and runtime/platform/build implications.
- Update the relevant TODO items and public behavior documentation with a change.
- Keep ignored `work/` scratch files and build output out of commits.
- Use Conventional Commit subjects, for example `feat(core): resolve local bucket
  dependencies`, `fix(core): preserve architecture URL fallback`, or
  `docs: document implementation milestones`.
- Keep commits focused and report tests actually run. A normal task does not
  authorize pushing or publishing; follow the user's requested Git scope.
