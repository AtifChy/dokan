# Contributing

Dokan targets Windows and uses a Rust 2024 workspace with Rust 1.93 or newer.
Use the committed `Cargo.lock` and keep `--locked` on build and test commands.
The first dependency fetch needs network access; the checks below assume
dependencies are cached.

Read [Architecture](ARCHITECTURE.md) for crate boundaries,
[TODO](TODO.md) for implementation status, and [Plan](PLAN.md) for the
remaining-work roadmap.

## Build and validate

Install [cargo-nextest](https://nexte.st/docs/installation/) once for Rust
unit and integration tests. To install from source:

```powershell
cargo +stable install cargo-nextest --locked
```

For a focused check, select the affected package and test target:

```powershell
cargo nextest run -p dokan-cli --test fresh_root --locked --offline
```

Keep Nextest's default concurrency. Cargo runs doctests separately.

Formatting uses the nightly toolchain pinned in `rust-toolchain.toml` because
the repository config enables rustfmt options that are not stable:

```powershell
cargo +nightly fmt --all --check
```

Run checks for the affected area first. For changes that cross crate boundaries,
run the broader workspace suite:

```powershell
cargo +1.93.0 check --workspace --all-targets --locked --offline
cargo nextest run --workspace --locked --offline
cargo test --workspace --doc --locked --offline
cargo +1.93.0 nextest run --workspace --locked --offline
cargo +1.93.0 test --workspace --doc --locked --offline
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
cargo nextest run -p dokan-cli --test completions --locked --offline --run-ignored all
```

Default tests use owned temporary roots, local Git repositories, generated
PowerShell scripts, inert fixtures, and loopback HTTP servers. They must not
install applications, evaluate user recipes, contact live upstream services,
modify the user's Scoop root, or alter the normal user environment registry
key.

Documentation-only changes need link, command, and status review. They do not
need Rust compilation or tests unless they change executable examples.

## Windows package smoke tests

Use Docker Desktop in Windows containers mode with Hyper-V isolation and
support for Windows Server Core LTSC 2025. From the repository root:

```powershell
cargo build --release --locked -p dokan-cli -p dokan-shim
docker compose run --rm --build local-smoke
docker compose run --rm --build global-smoke
```

These opt-in tests use Scoop's live `main` and `extras` buckets. `local-smoke`
runs as `ContainerUser`. `global-smoke` executes upstream recipes as
`ContainerAdministrator` with `--global`. Both services use disposable
containers with no host directory mounts. Run the script through Docker only.

Each test installs, checks, and uninstalls 7-Zip, Git, ripgrep, and Notepad++.
Checks cover inventory, package prefixes, scope, hooks, CLI shims, and removal.
The GUI check reads the Start Menu shortcut, starts its target, verifies that
the editor stays running for three seconds, then stops it. Server Core has no
interactive desktop for visual checks.

The first run downloads a large Windows base image and installs Microsoft's
signed x64 Visual C++ runtime in the image. Docker retains the images after
removing the container. Rebuild the release binaries after source changes.

With a terminal, the tests resolve CLI shims through the persisted PATH.
Use `docker compose run --rm -T local-smoke` or
`docker compose run --rm -T global-smoke` to check redirected installs,
which leave PATH unchanged and run shims by absolute path.

## Measurements

The bucket synchronization comparison uses local fixtures and asserts no
wall-clock thresholds:

```powershell
cargo nextest run -p dokan-core --release --test bucket_sync --locked --offline --run-ignored only --no-capture sync_disk_benchmark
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
