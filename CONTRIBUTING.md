# Contributing

Dokan targets Windows and uses a Rust 2024 workspace with Rust 1.93 or newer.
Use the committed `Cargo.lock` and keep `--locked` on build and test commands.
The first dependency fetch needs network access; the checks below assume
dependencies are cached.

Read [Architecture](ARCHITECTURE.md) for crate boundaries,
[TODO](TODO.md) for implementation status, and [Plan](PLAN.md) for the
remaining-work roadmap.

## Build and validate

Formatting uses the nightly toolchain pinned in `rust-toolchain.toml` because
the repository config enables rustfmt options that are not stable:

```powershell
cargo +nightly fmt --all --check
```

Run checks for the affected area first. For changes that cross crate boundaries,
run the broader workspace suite:

```powershell
cargo +1.93.0 check --workspace --all-targets --locked --offline
cargo test --workspace --locked --offline
cargo +1.93.0 test --workspace --locked --offline
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
pwsh -NoProfile -File scripts/test-install.ps1
```

The installer tests use local release assets. They do not install Dokan into the
user's package root.

For changes confined to a behavior, run its focused test or integration target
and the relevant lint. PowerShell tests require Windows PowerShell 5.1 or
PowerShell 7 on `PATH`; at least one engine must be available. To run the
completion smoke tests, use clean PowerShell and Nushell sessions:

```powershell
cargo test -p dokan-cli --test completions --locked --offline -- --include-ignored
```

Default tests use owned temporary roots, local Git repositories, generated
PowerShell scripts, inert fixtures, and loopback HTTP servers. They must not
install applications, evaluate user recipes, contact live upstream services,
modify the user's Scoop root, or alter the normal user environment registry
key.

Documentation-only changes need link, command, and status review. They do not
need Rust compilation or tests unless they change executable examples.

## Measurements

The bucket synchronization comparison uses local fixtures and asserts no
wall-clock thresholds:

```powershell
cargo test -p dokan-core --release --test bucket_sync sync_disk_benchmark --locked --offline -- --ignored --nocapture
```

See the [bucket sync measurements](docs/bucket-sync-performance.md),
[search measurements](docs/search-performance.md),
[artifact publication measurements](docs/artifact-ownership-performance.md),
and [batch uninstall measurements](docs/batch-uninstall-performance.md) for
the scope and limitations of each local benchmark.

## Releases

The tagged `v*` workflow builds and publishes the Windows x64 release archive
and `SHA256SUMS`. Release assets are built locally with
`scripts/package-release.ps1`. To bump the workspace version, run:

```powershell
pwsh -NoProfile -File scripts/bump-version.ps1 X.Y.Z
```

The script updates `Cargo.toml`, `Cargo.lock`, and version examples, then prints
the tag steps. Do not publish unless requested.

## Change conventions

- Keep CLI parsing and presentation separate from core behavior.
- Treat command syntax and runtime support as separate. Clap help does not prove
  an operation is implemented.
- Update the relevant checklist and public documentation when behavior changes.
- Explain dependency feature, platform, runtime, and build implications.
- Keep `work/`, build output, generated artifacts, and machine-specific files
  out of commits.
- Use focused Conventional Commits. Examples:
  `feat(core): resolve local bucket dependencies` and
  `docs: clarify package recovery boundaries`.
- Report the checks actually run. Do not push or publish without a request.
