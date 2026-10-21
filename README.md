# Dokan

A Windows package manager in Rust, with manifest types in `dokan-core` and a thin
Clap CLI in `dokan-cli`.

## Current functionality

```powershell
cargo run -p dokan-cli -- inspect --manifest .\app.json --json
```

Omit `--json` for readable output. Inspection reads a local manifest and never
executes scripts or downloads artifacts. Package-management operations remain
unimplemented. There is no `plan` CLI command.

## Scoop schema coverage

The source model represents all **31 named root properties** in Scoop schema.json
at commit `e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f`, together with the named fields
in its architecture, installer/uninstaller, license, module, checkver, autoupdate,
and hash-extraction objects. A synthetic fixture and regression tests live in
`crates/dokan-core/tests/fixtures/schema-fields.json` and `tests/schema_fields.rs`.

Source: [Scoop schema.json](https://github.com/ScoopInstaller/Scoop/blob/e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f/schema.json).

This is **field modeling and partial validation**, not complete JSON Schema
conformance or implementation of every field's runtime behavior.

The parser checks typed shapes, required version/license identifiers, selected
nonempty lists, binary/persist tuple lengths, and shortcut lengths. It supports
string/object SourceForge rules, object/list hash extraction, and both `jp` and
`jsonpath` keys. Script text and update templates remain literal. Unknown keys
are retained and reported rather than rejected.

Remaining schema differences include:

- URI, hash, regex, JSONPath, and version-pattern validation.
- Hash extraction `mode` and algorithm enum restrictions.
- Array uniqueness and some minimum-length constraints.
- The uninstaller `oneOf` requirement for `file` versus `script`.
- Exact `additionalProperties` rules and properties allowed in each context.
- Arbitrary object values: `cookie` and environment maps currently require strings.
- `null` handling and binary/persist tuple limits differ from the schema.

`LoadedManifest::manifest()` exposes typed source data, including cookies,
`$schema`, and comments. These source-only properties are not repeated in the
inspection report. `LoadedManifest::document()` retains original JSON values,
but not source whitespace or key order. Inputs are limited to 1 MiB.

Inspection JSON uses schema version **2**. Downloads contain URL/hash lists;
`installation` contains effective settings for `default` and each architecture.
Architecture properties inherit root values individually; objects replace whole
properties rather than merging their members. `unknown_fields` contains extension
paths. Normalized reports include license, binaries, persistence, environment and
extraction settings, shortcuts, scripts, suggestions, notes, modules, and update
recipes. Report schema versions describe Dokan output, not the Scoop input format.

## Development

```powershell
cargo test --workspace --locked --offline
cargo fmt --all --check
cargo clippy -p dokan-core --all-targets --locked --offline -- -D warnings
```
