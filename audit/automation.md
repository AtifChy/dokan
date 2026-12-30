# Automation maintenance audit

Static review only. Verification below is proposed for future changes. No tests or workflows ran.

## Top findings

1. **Protect installer backups first.** `install.ps1:381–393,408–417` deletes wildcard matches before checking ownership. At `491–500,522–530`, a failed first backup can trigger removal of the untouched second executable. Track successful moves, undo only those moves and retain unresolved backups. This adds a little state and may leave files for recovery. **Verify:** in a disposable root, lock the first executable during an upgrade and compare both original hashes and the marker afterward. Confirm an unmanaged `.old-personal` directory survives refusal.
2. **Distinguish successful CI from available binaries.** `.github/workflows/ci.yml:108–118` uploads only on full main runs and retains artifacts for seven days. `.github/workflows/smoke.yml:41–58` assumes every successful base run has them. Check availability and rebuild the exact base on a miss. This costs an occasional build while preserving commit identity. **Verify:** cover a full run, a lightweight merge and an expired artifact. Reject API errors and never substitute another SHA.
3. **Pass the package version to smoke.** `.github/workflows/package.yml:31–35` already resolves the version. `.github/workflows/smoke.yml:67–72` recovers it with a second, looser grammar than `scripts/release-files.ps1:5–7`. Expose a reusable workflow output and require exactly the expected ZIP. One extra output removes a parser while retaining installer checksum verification. **Verify:** try stable and numbered RC archives, an extra ZIP, a mismatched name and a bad checksum.

## File decisions

| File | Recommendation or reason to keep |
| --- | --- |
| `install.ps1` | Share the unmanaged-bin check across install and removal before cleanup. Keep the bootstrap self-contained for remote invocation. |
| `scripts/check-release-files.ps1` | Keep both the exact file set and full generated-content comparisons. A filename check alone would allow unrelated installer edits through lightweight CI. |
| `scripts/dokan-refreshenv.ps1` | Replace nested PATH scans and array growth at 20–35 with a case-insensitive set plus ordered output. Preserve machine-first order and session-only entries. |
| `scripts/mark-released.ps1` | Filter by pending label in `gh pr list` before the 100-result cap. Resolve the tagged label once, lazily, after validating a release. |
| `scripts/package-release.ps1` | Prefer mandatory `-Version` if local tag inference can retire. CI already supplies it and `GITHUB_REF_NAME` can be a branch. |
| `scripts/prepare-release.ps1` | Keep regeneration from the base changelog and explicit previous-tag range so retries cannot append the same notes twice. |
| `scripts/publish-release.ps1` | Replace the 100-release scan with a tag-specific lookup that includes drafts. Treat only confirmed absence as permission to create. |
| `scripts/release-files.ps1` | Derive the generated-file portion of `$ReleaseFiles` from the edit pattern keys. Keep manifest and changelog explicit. |
| `scripts/smoke-packages.ps1` | Define each app’s bucket and shim alias once for install, command checks and removal. Keep GUI and Git assertions explicit. |
| `scripts/sync-release-pr.ps1` | Keep the stale-main guard, unchanged-tree exit and fast-forward push. Each handles a distinct retry or concurrency case. |
| `scripts/test-install.ps1` | Table-drive the ordered RC steps at 124–133 with expected exit codes. Preserve the shared root and per-step diagnostics. |
| `scripts/test-release-versions.ps1` | Keep the pairwise matrix. Six versions cover equality, reverse transitions, numeric RC ordering and promotion cheaply. |
| `scripts/verify-release-version.ps1` | Use fully qualified tag refs as in `mark-released.ps1` and locked Cargo metadata. Correct the pre-build comment since publication calls it after packaging. |
| `Dockerfile` | Keep the signed runtime installation before profile selection and binary copy so source rebuilds can reuse that layer. |
| `.dockerignore` | Keep the narrow allowlist for both profiles. It excludes unrelated Cargo output from the Windows build context. |
| `compose.yaml` | Keep the shared image anchor and separate service users. Both scopes exercise identical binaries in fresh containers. |
| `.github/workflows/ci.yml` | Extract the nested mode decision at 45–75 into a script with explicit inputs. Preserve full checks when prior success cannot be established. |
| `.github/workflows/package.yml` | Expose the metadata version as a workflow output. Keep the optimized launcher test because normal CI uses debug binaries. |
| `.github/workflows/release-please.yml` | Keep the open-PR lookup on retries. An existing PR can need synchronization even when the action creates nothing. |
| `.github/workflows/release.yml` | Keep a fresh merged-PR check before packaging. Compare its filter at 23–27 with CI lines 53–57 whenever branch or label policy changes. |
| `.github/workflows/smoke.yml` | Resolve artifacts before starting Docker so missing inputs fail early. Retain separate debug and packaged paths. |
| `release-please-config.json` | Keep `skip-changelog` while git-cliff owns the file. Compare PR sections with git-cliff output before removing apparently duplicated categories. |
| `.release-please-manifest.json` | Keep the single root entry because all workspace packages advance together. |
| `cliff.toml` | Keep the final skip rule for unrelated commits. Check RC-to-RC notes against the explicit range in `prepare-release.ps1:20–22` before broadening the stable tag pattern. |
| `Cargo.toml` (release profile) | Measure clean build time and both binary sizes before changing fat LTO or codegen units. Packaging enforces a 25 KiB shim budget. |
