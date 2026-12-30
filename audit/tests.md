# Integration test maintenance audit

Static review of 72 files under `crates/dokan-{cli,core,shim}/tests/`. Paths below start at the named crate’s `tests/`. No tests or fixture generators ran. Hex inputs stayed encoded. Performance suggestions are unmeasured.

## Priorities

1. **Share the core install fixture.** `dependency_install.rs:14–111` and `package_updates.rs:15–123` duplicate the temporary store, mutable responses, request log, recipe editing, repository, installer and server teardown. Move these into `support/` with an explicit initial version (`upstream-build` at line 63 versus `1.0` at line 64). Keep the Windows launcher extension local. This couples fixture maintenance across two targets, so construct fresh state per test. Verify request order, bad responses, offline reuse and retained versions in both targets.
2. **Avoid rebuilding range bodies.** Core `support/download_server.rs:23–30,225–230` fills 10 MiB + 1 for each ordinary large response, including probes. Reuse immutable `Bytes` as at lines 32–44 and slice for the threshold. Core `download.rs:203` can use the length constant directly. A static buffer lives until process exit. Compare peak memory and allocation counts on identical runs, retaining byte order, threshold, fallback and concurrency checks at `download.rs:39–166`.
3. **Extract CLI output helpers first.** `portable.rs:33–49,393–400`, `shims.rs:47–63`, `sources.rs:46–52,68–85` and `updates.rs:48–55` repeat success decoding, path normalization or table parsing. Share small helpers by consumer. A universal command wrapper risks losing the empty PATH in `sources.rs:26–38` or the absent profile variables in `portable.rs:15–31`. Verify native bucket operations, path comparisons, clean table output and missing-root cases.
4. **Separate loopback lifetime from routing.** CLI `portable.rs:117–125,180–188` and core `remote_manifest.rs:21–23,44–46,92–94` illustrate repeated bind, address and spawn code. Use a small per-crate guard with an explicit stop operation for offline transitions. Keep route definitions and counters visible. Verify distinct origins, request counts and refusal after shutdown. Avoid a new shared crate for this plumbing.

## dokan-cli

| Source | Recommendation |
|---|---|
| `completions.rs` | Keep shared bucket seeding and script saving. Native shell registration and quoting need separate assertions. |
| `fresh_root.rs` | Keep local and global paths explicit. Creating either directory in shared setup would mask unexpected writes. |
| `install_features.rs` | Share the static artifact server across the three binds at 96, 222 and 325. Keep engine and log overrides local. |
| `logging.rs` | Keep `search` scoped to filter cases so help and version can exercise startup independently. |
| `portable.rs` | Use the loopback guard for the 12 listeners. Preserve counters and explicit shutdown before offline reinstall. |
| `self_update.rs` | Keep the two direct invocations. Unmanaged execution and root rejection have different prerequisites. |
| `shims.rs` | Reuse `resolved` and `success`. Keep PE subsystem inspection beside the executable fixture. |
| `sources.rs` | Share registry expiry with `updates.rs` (13–24 and 18–30 respectively). Keep closed stdout and empty PATH explicit. |
| `updates.rs` | Reuse expiry and success helpers. Preserve Git deletion staging via `update_all` and cache-specific cell matching. |

## dokan-core

| Source | Recommendation |
|---|---|
| `bucket_sync.rs` | Share Git index, tree and parent commit steps with `search_cache.rs`. Preserve deletion staging and keep setup outside benchmark timing. |
| `buckets.rs` | Add a local constructor returning the temp owner, upstream and store for normal refresh cases. Leave absent and redirected layouts explicit. |
| `cache.rs` | Keep `open` separate from temp creation. Recovery and lease cases must control exactly when owners close. |
| `catalog.rs` | Keep bucket registration order visible. The existing `write` helper covers the common filesystem work. |
| `dependency_install.rs` | Use the shared fixture with the opaque initial version. Keep ordered bucket inputs and graph expectations local. |
| `digest.rs` | Keep `algorithms()` and exhaustive byte cases. Length and error offsets are parser contracts. |
| `download.rs` | Use the size constant at 203. Keep independent two-range byte comparisons and five-range request counts. |
| `download_progress.rs` | Keep event capture local and reuse the existing server gates for deterministic cancellation. |
| `download_source.rs` | Keep rejection tables grouped by error category so filename decoding and URL validation remain distinguishable. |
| `entries.rs` | Keep `load` and `info` thin. Inline arrays expose the flat-list versus nested-alias distinction. |
| `install.rs` | Factor the repeated fresh store and private registry setup into a Windows helper retaining both owners. Keep global and rollback setup explicit. |
| `install_contract.rs` | Share engine discovery with the other Windows parity tests. Keep the pinned driver and extraction expectations together. |
| `layout.rs` | Keep both initialization orders in one loop and junction rejection separate to expose filesystem side effects. |
| `logging.rs` | Reuse loopback startup. Keep per-test subscriber guards and buffers isolated for level and secret checks. |
| `manifest.rs` | Keep raw malformed and oversized bytes inline. A JSON builder would normalize the input before parsing. |
| `package_updates.rs` | Use the shared fixture with `1.0`. Derive shim options from the same proxy and cache defaults as `installer`. |
| `path_display.rs` | Keep rendered messages paired with stored-path and error-source checks to detect destructive normalization. |
| `plan.rs` | Keep loaded manifests alive beside borrowed plans. Limit helpers to loading repeated valid inputs so fallback choices stay visible. |
| `powershell.rs` | Share canonical engine discovery at 19–36 with `powershell_session.rs:25–41`. Preserve the failure when no engine exists. |
| `powershell_session.rs` | Factor ordinary session startup using existing `options` and `context`. Keep fresh workers per case and explicit startup, cancellation and poisoning paths. |
| `process.rs` | Keep the self-spawned worker and socket handshakes. They distinguish parent exit from descendant cleanup without fixed sleeps. |
| `remote_manifest.rs` | Share listener lifetime across three routers. Keep unsafe redirects and size boundaries in their own cases. |
| `repository.rs` | Add a fixture method for a registered single `main` bucket. Keep multi-bucket order and registration failures explicit. |
| `schema_fields.rs` | Keep the expected field inventory independent of the model so missing typed fields remain detectable. |
| `script_shims.rs` | Share engine enumeration while preserving the original executable path where wrapper identity matters. Keep literal escaping local. |
| `search_cache.rs` | Reuse Git commit plumbing at 341–359. Keep raw obsolete schema and corruption writers independent of current storage code. |
| `staging.rs` | Share common MSI column definitions at 180, 372 and 2034 with `powershell_session.rs:1607`. Leave differing rows and media layouts in each builder. |
| `stream_verification.rs` | Parse `stream-digests.json` once per process with `LazyLock` at 18–20 if repeated lookups justify it. Keep verifier state fresh. |
| `verification.rs` | Keep policy precedence cases separate from streaming tests. They check intent before any bytes arrive. |
| `version_ordering.rs` | Keep the batched pair file and per-engine driver invocation to amortize process startup. |
| `support/cabinet.rs` | Keep checksum and MSZIP generation together so staging and hook tests use the same cabinet encoding. |
| `support/download_server.rs` | Share immutable range data and remove the redundant zero-permit gate override at 80–83, already set at 65. |
| `fixtures/inno/generate.rs` | Keep regeneration offline and separate from test execution. Split compiler extraction and inert fixture writing at 26 for easier review. |

## dokan-shim

| Source | Recommendation |
|---|---|
| `launcher.rs` | Keep the self-hosted target. Share handle cleanup for native launches while leaving startup flags and invalid stdin visible. |

## Fixture inputs

| Group | Treatment |
|---|---|
| CLI `fixtures/plannable.json` and core `fixtures/{architectures,portable,schema-fields,version-manager}.json` | Keep consumer-specific examples independent. Merging them would obscure omitted fields and fallback behavior. |
| Core `fixtures/stream-digests.json` | Retain fixed expected vectors independent of the verifier. |
| Core `fixtures/inno/` | Keep four encoded samples, two installer scripts, payload, provenance, license and README together. Generator reviewed above. |
| Core `fixtures/scoop/` | Keep the three drivers separate for hooks, installation and updates. Preserve all five pinned excerpts, three provenance records, license and README as reference inputs. |

## Verification after changes

Run affected targets first, for example `cargo nextest run -p dokan-core --test dependency_install --test package_updates --locked --offline`. Check Windows-specific cases with both PowerShell engines available. Then run `cargo nextest run --workspace --locked --offline` at default concurrency and `cargo test --workspace --doc --locked --offline`. Compare test inventories and confirm fixture files remain unchanged.
