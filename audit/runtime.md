# Runtime, launcher and build review

## PowerShell and processes

Paths relative to `crates/dokan-core/src/`.

| File | Decision |
| --- | --- |
| `powershell/bridge.ps1` | Lines 158–159 cut notes with `Substring`. Reuse the surrogate-aware rule at 51–57. Reset the shared truncation flag for each result and explicitly handle a zero limit before indexing. |
| `powershell/compat.ps1` | Apply the same rule at 146–153 for both per-line and remaining session limits. Lines 314–465 repeat path resolution five times. Extract only that calculation, retaining public pipeline binding, switch rejection and Dark's distinct request shape. |
| `powershell/events.rs` | Keep the terminal error record independent of queue delivery. Dropped diagnostics must leave failure details available. |
| `powershell/helpers.rs` | Combine identical directory rejection arms at 150–159. Share `HookArchiveError` conversion at 380–391 and 486–497 with action-specific cancellation text. Retain the public serde variants. |
| `powershell/mod.rs` | Keep explicit engine selection distinct from PATH fallback. Continue delegating execution and limits to `run_process`. |
| `powershell/pipe.rs` | Keep the token and local allocation guards. Their cleanup functions differ, and the security descriptor must survive pipe creation. |
| `powershell/protocol.rs` | Keep `read_counted` as the single length gate. Add response-ID mismatch cases alongside framing tests when changing session dispatch. |
| `powershell/session.rs` | Share phase-context validation at 505–515 and 646–656. At 517–525 serialize a borrowed phase record with payloads directly through `write_json` instead of constructing and modifying a JSON tree. Keep the size limit and compare the parsed wire shape. |
| `process/mod.rs` | Keep `Tail` and its chunk-boundary tests. A growing `Vec` followed by truncation would lose the bounded working set. |
| `process/windows.rs` | Share the two `select!` branches' read-result handling at 99–120 with `drain` if it stays a simple function. Keep independent reads, one live wait future, a combined byte budget and a separate cleanup deadline. |

**Output capture needs a separate resource fix.** `compat.ps1:143` collects the entire hook output before limiting each line. After the text allowance runs out the loop still emits empty frames. The counter measures UTF-16 units, while `session.rs:922–937` measures UTF-8 bytes. Stream captured items, bound frame count as well as text, report truncation once and keep consuming the hook to completion. Test many empty lines, information-stream ordering, terminating errors and a final observable hook action. On both engines compare observer output, frame count and peak memory. Changing the pipeline can change error timing.

**Keep request correlation consistent.** `session.rs:958–975` handles a matching `Failed` response and passes other responses through. `run_inner` checks the ID again, while `environment` and `notes` accept `Failed { error, .. }` at 609 and 675. Reject mismatched failures in `exchange` before recording events. Test stale IDs on all three operations, first helper failure, cancellation on drop and failed-session closure. Keep shutdown separate because it awaits the worker.

## Self-update and shared core

| File | Decision |
| --- | --- |
| `self_update/mod.rs` | Keep the ownership recheck after downloading at 328–339. The installed files could have changed since discovery. Format the installed version once inside the initial worker. |
| `self_update/activation.rs` | `optional_hash` at 292 checks metadata before `file_hash` checks it again. If simplifying, share ordinary-file validation while keeping absence distinct from an invalid path. Preserve journal order, no-overwrite moves and rollback checks. |
| `self_update/release.rs` | `discover` and `stage` each construct a client at 147 and 245. Pass one per operation from `run` after local validation. Preserve redirect restrictions and offline recovery. Count client builds and loopback connections before claiming a latency benefit. |
| `self_update/tests.rs` | Share the two staged binary writes at 83–85 and 106–108. Retain separate assertions for successful ownership and interrupted publication. |
| `error.rs` | Keep structured manifest, plan and dependency errors. Their source chains distinguish failures when CLI summaries share wording. |
| `layout.rs` | Keep top-level names together. Leave journals and temporary filenames with the stores that own them. |
| `lib.rs` | Keep explicit exports and Windows gates. Broad glob exports would expose internal implementation choices. |
| `root.rs` | Keep separate precedence rules with the existing shared empty-variable filter. Avoid implicit selection inside stores. |
| `timestamp.rs` | Share the signed-second bounds check across `from_second`, `TryFrom<SystemTime>` and parsing. Keep pre-epoch fractional conversion and offset validation covered. |

## Launcher and workspace

| File | Decision |
| --- | --- |
| `crates/dokan-shim/src/format.rs` | Keep the borrowed UTF-16 parser shared by installer and executable. Preserve exact termination and trailing-data rejection. |
| `crates/dokan-shim/src/lib.rs` | Keep the bounded encoder on the installer side. Preserve unpaired native path units and limit tests. |
| `crates/dokan-shim/src/main.rs` | Keep the C entry point and shared source module. Check the release binary size before introducing a runtime dependency. |
| `crates/dokan-shim/src/windows.rs` | `append` at 306 can use `copy_from_slice` after checked splitting if release size holds. Keep argument-tail forwarding and handle inheritance local to the launcher. |
| `crates/dokan-core/build.rs` | `strip_script` assumes every line can be trimmed. Document that restriction or test embedded script parity before adding multiline literals. Consider prepending the BOM at build time to remove the two per-session buffer builds at `session.rs:1671–1673`. |
| `Cargo.toml` | Keep shared dependency versions. Compare release profile alternatives on search, extraction, build time and both executable sizes before changing defaults. |
| `crates/dokan-core/Cargo.toml` | Keep encoder features dev-only. `inno` pulls an older `lzma-rust2` than core and `sevenz-rust2`. Revisit when upstream constraints converge. |
| `crates/dokan-cli/Cargo.toml` | Keep Clap and completion generation here. Preserve the separate test runtime features. |
| `crates/dokan-terminal/Cargo.toml` | Keep the in-memory terminal test-only. Shared tracing versions still allow subscriber setup in the CLI. |
| `crates/dokan-shim/Cargo.toml` | Keep the narrow `windows-sys` runtime boundary. The higher-level `windows` dependency is for tests. |
| `Cargo.lock` | `cargo tree -d` shows multiple versions of `lzma-rust2`, `syn`, `windows-link` and `windows-sys`. Separate proc-macro build costs from shipped code. Avoid manual lockfile edits. |
| `rust-toolchain.toml` | Stable is selected. No workspace `rust-version` is declared. Treat older-toolchain results as historical evidence. |
| `rustfmt.toml` | Preserve nightly formatting settings separately from the stable build toolchain. |
| `.gitattributes` | Keep LF rules for embedded scripts and pinned fixture hashes. |
| `.gitignore` | Keep scratch, build, distribution and graph outputs out of source reviews. |
