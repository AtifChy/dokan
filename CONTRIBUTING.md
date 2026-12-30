# Contributing

Dokan targets Windows and uses a Rust 2024 workspace with current stable Rust.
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
cargo +stable nextest run -p dokan-cli --test fresh_root --locked --offline
```

Keep Nextest's default concurrency. Cargo runs doctests separately.

Formatting uses the nightly toolchain because the repository config enables
rustfmt options that are not stable. Install nightly rustfmt and check
formatting:

```powershell
rustup toolchain install nightly --component rustfmt
cargo +nightly fmt --all --check
```

Run checks for the affected area first. For changes that cross crate boundaries,
run the broader workspace suite:

```powershell
cargo +stable check --workspace --all-targets --locked --offline
cargo +stable nextest run --workspace --locked --offline
cargo +stable test --workspace --doc --locked --offline
cargo +stable clippy --workspace --all-targets --locked --offline -- -D warnings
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

**Merge the release PR to publish.** Keep it open while more changes land.
Pushing a tag alone does not start a release.

1. After CI passes on the latest push to `main`,
   [Release Please](https://github.com/googleapis/release-please) maintains
   `release-please--branches--main`. The `versioning` and `prerelease`
   settings in [the configuration](release-please-config.json) increment
   candidates automatically (`0.1.0-rc1`, `0.1.0-rc2`, and so on). To promote
   the current candidate to the final release, set `release-as` to `0.1.0` in
   the configuration. Remove that override after the final release so future
   releases increment automatically.
2. The [preparation workflow](.github/workflows/release-please.yml) reads the
   proposed version from `.release-please-manifest.json`, synchronizes the
   Cargo workspace, lockfile and examples, then runs [git-cliff](https://git-cliff.org/)
   with [cliff.toml](cliff.toml). Review the resulting [changelog](CHANGELOG.md).
   The workflow regenerates those files on subsequent runs.
3. Check the latest PR commit for a passing [CI check](.github/workflows/ci.yml).
   CI skips the initial manifest-only change and cancels superseded PR runs.
   Only the same-repository release branch and its merged release commit on
   `main` (when its parent already has a passing `main` CI run) use lightweight
   checks. These require the six generated files and reject unrelated changes to
   the Cargo files, installer or README. Ordinary PRs and all other `main`
   pushes run the full suite.
   Release PR [smoke tests](.github/workflows/smoke.yml) reuse the Nextest
   binaries from the successful `main` push at the PR's exact base commit.
   Those binaries report the previous version. The artifact expires after
   seven days. If needed, rerun the corresponding `main` push CI before
   retrying smoke tests.
   Nightly runs at 02:17 UTC and manual runs use the optimized release archive.
   Review failures before merging. These network-dependent checks are advisory.
4. Leave the `autorelease: pending` label in place. Merge the PR into `main`.
   After CI passes on the merged commit, the [publication workflow](.github/workflows/release.yml)
   checks the merged PR identity and [builds the versioned archive](.github/workflows/package.yml).
   It tests the optimized shim and bootstraps the archive before creating an
   annotated `vX.Y.Z` or `vX.Y.Z-rcN` tag. Candidates are GitHub prereleases
   and require explicit `-Version` selection in the installer.
   A separate job publishes the ZIP and `SHA256SUMS`
   with the reviewed changelog section. After CI succeeds, **Prepare release PR**
   verifies the annotated tag, merge commit and published assets, then replaces
   `autorelease: pending` with `autorelease: tagged` before running Release Please.

### Repository setup

For automatic PR checks, install a GitHub App on this repository with
read/write **Contents**, **Pull requests**, and **Issues** permissions.
In **Settings → Secrets and variables → Actions**, add its client ID as
the variable `RELEASE_APP_CLIENT_ID` and its PEM private key as the secret
`RELEASE_APP_PRIVATE_KEY`. Keep the key out of the checkout.

Without an App, enable **Settings → Actions → General → Allow GitHub Actions
to create and approve pull requests**. The workflow then uses `GITHUB_TOKEN`.
Bot-created events may not trigger PR checks. Manually dispatch **CI** and
**Live Windows smoke tests** on the release branch if needed. The App is
recommended when branch protection requires checks.

Protect `main` with a required PR and the `check` job. Allow the publication
workflow to create `v*` tags. Only merge a release PR when publication is
authorized. To retry preparation, dispatch **Prepare release PR** on `main`.
If only the label update failed, retry **Prepare release PR** after a successful
`main` push. It can repair a previous merged PR without rebuilding or uploading
assets. For failed publication, rerun failed jobs on the original CI run. The script
checks existing tags against the commit and resumes drafts without replacing
published releases.

### Local checks

Use PowerShell 7 from the repository root. To check the version files:

```powershell
pwsh -NoProfile -File scripts/check-release-files.ps1
```

For a local preparation rehearsal, use a disposable clone with full tag history
and git-cliff 2.14.2. Set the proposed version in `.release-please-manifest.json`
and run `./scripts/prepare-release.ps1 -Base HEAD` before committing anything.
This updates the working tree without pushing or publishing. Preparation and
PR validation share [the version edit rules](scripts/release-files.ps1).
Keep [branch synchronization](scripts/sync-release-pr.ps1) and
[PR labeling](scripts/mark-released.ps1) in CI. Both write to GitHub.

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
