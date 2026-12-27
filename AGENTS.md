# Working on dokan

## Scope and source of truth

- Follow the user's instructions and repository code over earlier chat summaries.
- Work in the current checkout. Ignored `work/` directories and other dokan copies
  are scratch/reference material, not evidence that features exist here.
- Read README.md, TODO.md, PLAN.md, and ARCHITECTURE.md before substantial changes.
- TODO.md owns completion status. Update relevant items when behavior changes;
  update the plan/architecture only when the direction or boundary changes.
- Keep parsing/modeling, schema validation, and runtime execution distinct.
  Never mark a feature implemented merely because it has a type or CLI option.
- Apply CLI feature work directly in `dokan-cli`, including relevant dependencies,
  tests and documentation. Commit focused changes when requested. Ignored `work/`
  references can inform implementation but do not replace active source changes.
- Prioritize the core. Preserve Scoop subcommands/flags, but do not reproduce
  case-insensitive command names, /? help, or --% semantics.
- Do not introduce a plan CLI command. Keep operation planning in the core.
- Shell completion is deferred until completion work; use clap_complete then.

## Architecture and Rust conventions

- Avoid semicolons in comments and user-facing messages.
- Explain the purpose of new or substantially changed functions in comments of at most five lines.
- Keep CLI help and messages simple and close to Scoop's wording.
- Use tracing macros for diagnostics. Keep subscriber configuration in the CLI.
- Name storage files and directories with constants in their owning modules.
- Keep dependency direction `dokan-cli -> dokan-core`. The core must not depend
  on Clap, print, prompt, exit, or select global configuration implicitly.
- Use Clap derives for arguments, validation, help, and completion metadata.
  Do not add another command registry or custom help/parser implementation.
- Keep the core architecture type independent of the CLI ValueEnum type.
- Use PathBuf/OS-native arguments for paths or opaque operands and String for
  text; use typed values for finite domains such as architecture.
- Use structured thiserror errors and preserve sources/context. Avoid blanket
  Box<dyn Error> returns where the error cases can be represented explicitly.
- Use `module/mod.rs` for modules with child files; keep standalone leaf modules
  as `module.rs`.
- Favor ordinary modules and concrete types. Add traits/crates when an actual
  substitution or build/runtime boundary justifies them.
- Honor Rust 2024 and the minimum Rust version declared in Cargo.toml. Do not
  adopt newer syntax without updating and verifying the compiler policy deliberately.
- Preserve literal script/template text and unknown extension data. Inspection
  must not evaluate recipes or make network/process calls.
- Treat versions as opaque upstream strings unless a feature requires a more
  specific interpretation. Do not assume all package versions are SemVer.
- Validate shapes before positional indexing. Test scalar/list/nested forms,
  per-property fallback, and whole-object replacement behavior when changing them.

## Dependencies and performance

- Keep development storage directories unversioned. Development databases can be
  reset or rebuilt when formats change. Defer migration design until after release.
- Prefer established crates for standard functionality when they fit the task;
  assess dependency footprint, allocations, Windows support, and compiler policy.
- Add dependencies when an implemented feature needs them; explain their role
  and relevant feature/platform/build costs. Keep Cargo.lock current.
- Shared versions belong in workspace.dependencies; consumers own usage/features.
- Borrow source data where useful; avoid serializing/reparsing inspection reports
  to drive the engine or cloning entire manifests for convenience.
- Bound transfer, extraction, and graph work. Stream large artifacts. Keep
  blocking extraction/process work away from asynchronous network workers.
- Async, boxing, and thin LTO are design choices, not evidence of faster execution.
  Measure representative workloads before making performance claims.
- Isolate necessary platform-specific/unsafe operations with documented
  invariants and suitable tests; keep them out of ordinary manifest logic.

## Validation and workflow

- Astra plans the work, defines each slice and its acceptance criteria, and
  coordinates subagents directly. Use Luna for focused implementation, tests,
  and targeted investigation. Use Sol for complex changes or independent review.
- Give each subagent a clear scope and only the context it needs. Parallelize
  independent tasks within a slice when their edits do not overlap. Leave
  integration and commits to Astra.
- Astra reviews the diff, verifies the acceptance criteria, and runs the
  relevant checks for each slice. When commits are requested, commit each
  validated slice before starting the next one.

See CONTRIBUTING.md for commands and the current lint baseline.

- Use `cargo nextest run` for Rust unit and integration tests. Start with the
  affected target, then run `cargo nextest run --workspace --locked --offline`
  for broader checks. Keep Nextest's default concurrency. Run doctests
  separately with `cargo test --workspace --doc --locked --offline`.
- Documentation-only changes need link/content review; do not add or repeat
  runtime tests just to validate prose.
- Keep offline tests deterministic. Use local fixtures and loopback servers for
  future transfer tests, not live internet services in the default suite.
- Do not silently skip required hooks, hashes, or unsupported install behavior.
- Keep downloaded/extracted/staged data in owned paths. A future executor must
  validate containment and journal activation; do not mutate a user's Scoop root
  as part of ordinary development tests.
- Do not discard unrelated user edits or turn partial work into success claims.
- Commit when requested, using Conventional Commits and focused, reviewable changes.
  Do not push, publish, or message third parties without the corresponding request.
- Ignore `target/` and `work/`; do not commit scratch repositories, staged copies,
  generated build artifacts, credentials, or machine-specific configuration.
