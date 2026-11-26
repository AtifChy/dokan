# Read-only tables with tabled

This is the original implementation guide for `list`, `bucket list` and `bucket known`,
prepared against commit `464da79`. The active CLI now uses rounded tables with
green headers on terminals and uncolored ASCII tables with headers when redirected. Its `list`
columns are Name, Version, Source and Updated. Its `bucket list` columns are
Name, Source, Manifests and Updated. The manifest count follows catalog discovery
rules and does not parse manifest contents. Both tables format stored UTC
timestamps in the system time zone, using `-` for unknown dates. See
[README.md](../README.md) for timestamp semantics. The steps and examples below
describe the earlier design.
The original implementation and tests were validated in an ignored reference
checkout under `work/read-only-tables/reference`. The historical steps below
cover that table renderer, before the timestamp metadata was added to the core.

## Current renderer

`TableOutput::Terminal { columns }` selects rounded borders, centered colored
headers and width-based wrapping. `TableOutput::Redirected` selects ASCII borders
and natural content width, without colors or automatic wrapping. Both modes
share row construction, alignment and padding, include headers for nonempty
tables, and preserve Unicode cell text and authored line breaks.

The current `write_rows(writer, headers, rows, output)` API has no header flag.
Empty row iterators emit nothing. Command handlers retain list filtering and
the explanatory message for an empty bucket list. Redirecting only stderr
does not change table style, because detection uses stdout.

## Historical output contract

Terminal stdout uses borderless tables with headers, two spaces between columns,
left and top alignment, and no trailing padding. The table grows to its content
width and wraps only when that exceeds stdout's terminal width. Longer columns
shrink first. Paths, revisions and opaque versions are wrapped rather than
truncated. Wrapping keeps words where possible and splits long unbroken values.
Existing record ordering, list filtering, path formatting and empty-result
behavior stay the same.

```text
Name               Version  Architecture
bat                0.25.0   64bit
liberationmono-nf  3.4.0    64bit
```

Redirected stdout retains the current tab-separated bytes and header policies:

| Command | Columns | Header when redirected |
| --- | --- | --- |
| `list` | Name, Version, Architecture | None |
| `bucket list` | Name, Source, Revision | `Name\tSource\tRevision` |
| `bucket known` | Name, Source | None |

Check stdout with `IsTerminal`, independently of progress visibility and stderr.
Redirecting only stderr must still produce a table. `NO_COLOR` needs no special
case because this renderer emits no ANSI styling or cursor controls.
An empty `list` emits nothing. An empty `bucket list` keeps its existing message.
`bucket known` must still return before opening a root or initializing storage.
Broken-pipe errors propagate to the existing entry-point policy.

For extremely narrow terminals the layout keeps a minimum two visible cells per
column, plus the two-space gaps. That is 6 columns for a two-column table and 10
for a three-column table. Below that floor the terminal may wrap naturally,
but no field is shrunk away. An unavailable terminal width falls back to 80.

## 1. Add the CLI-only dependency

Add this to `[workspace.dependencies]` in the root `Cargo.toml`:

```toml
tabled = { version = "=0.22.0", default-features = false }
```

Add this to `[dependencies]` in `crates/dokan-cli/Cargo.toml`:

```toml
tabled = { workspace = true, features = ["std"] }
```

The exact version is the tested starting point, not a compiler compatibility
promise for future versions. Only `std` is needed for `Builder` and `Table`.
The derive macros, assertion helpers, general macros and ANSI features stay off.
The selected normal dependency tree is `tabled -> papergrid -> bytecount, fnv,
unicode-width`. These are formatting dependencies with no terminal backend or
native build toolchain added. Cargo can record optional packages in the lockfile
even when they are not compiled. Existing `console` supplies terminal detection
and dimensions. Regular `Table` buffers cell data and rendering allocates an
output string, so this guide makes no speed or memory advantage claim.

Refresh the active workspace lockfile only after applying the dependency entries:

```powershell
cargo check -p dokan-cli --all-targets
```

Review the `Cargo.lock` diff. Use `--locked --offline` for subsequent checks once
the dependencies are cached. Do not replace the entire lockfile from a different
checkout. API references: [tabled](https://docs.rs/tabled/0.22.0/tabled/),
[width settings](https://docs.rs/tabled/latest/tabled/settings/width/index.html),
[features](https://docs.rs/crate/tabled/0.22.0/features).

## 2. Add the shared renderer and its tests

Add `mod table;` alongside the other module declarations in
`crates/dokan-cli/src/main.rs`. Create `crates/dokan-cli/src/table.rs` with the
following code. All layout decisions are local to the CLI. The explicit output
mode and writer allow deterministic tests without changing terminal state or
process environment. `plain_header` preserves each command's existing redirected
header policy. Empty iterators are checked before creating any table.

```rust
use std::io::{self, IsTerminal, Write};

use tabled::{
    builder::Builder,
    settings::{Alignment, Modify, Padding, Style, Width, object::Columns, peaker::PriorityMax},
};

/// Select human-facing tables independently of mutation progress visibility.
#[derive(Clone, Copy)]
pub(crate) enum TableOutput {
    Plain,
    Terminal { columns: usize },
}

/// Inspect stdout only so redirecting diagnostics does not disable aligned tables.
pub(crate) fn stdout_output() -> TableOutput {
    if io::stdout().is_terminal() {
        let columns = usize::from(console::Term::stdout().size().1);
        TableOutput::Terminal {
            columns: if columns == 0 { 80 } else { columns },
        }
    } else {
        TableOutput::Plain
    }
}

/// Render a compact table or retain the command's original tab-separated contract.
pub(crate) fn write_rows<const N: usize>(
    writer: &mut impl Write,
    headers: [&str; N],
    rows: impl IntoIterator<Item = [String; N]>,
    plain_header: bool,
    output: TableOutput,
) -> io::Result<()> {
    let mut rows = rows.into_iter().peekable();
    if rows.peek().is_none() {
        return Ok(());
    }

    let columns = match output {
        TableOutput::Plain => {
            if plain_header {
                writeln!(writer, "{}", headers.join("\t"))?;
            }
            for row in rows {
                writeln!(writer, "{}", row.join("\t"))?;
            }
            return Ok(());
        }
        TableOutput::Terminal { columns } => columns,
    };
    // Keep two visible cells per column so tiny terminals cannot erase fields.
    let columns = columns.max(N.saturating_mul(4).saturating_sub(2));
    let mut builder = Builder::default();
    builder.push_record(headers);
    for row in rows {
        builder.push_record(row);
    }
    let mut table = builder.build();
    table
        .with(Style::empty())
        .with(Alignment::left())
        .with(Alignment::top())
        .with(Padding::new(0, 2, 0, 0))
        .with(Modify::new(Columns::last()).with(Padding::zero()))
        .with(
            Width::wrap(columns)
                .keep_words(true)
                .priority(PriorityMax::default()),
        );

    for line in table.to_string().lines() {
        writeln!(writer, "{}", line.trim_end_matches(' '))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Long names shift all later columns together without adding borders or tabs.
    #[test]
    fn terminal_rows_share_measured_columns() {
        let mut bytes = Vec::new();
        write_rows(
            &mut bytes,
            ["Name", "Version", "Architecture"],
            [
                ["bat", "0.25.0", "64bit"].map(str::to_owned),
                ["liberationmono-nf", "3.4.0", "64bit"].map(str::to_owned),
            ],
            false,
            TableOutput::Terminal { columns: 100 },
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "Name               Version  Architecture\nbat                0.25.0   64bit\nliberationmono-nf  3.4.0    64bit\n"
        );
    }

    /// Redirected output retains exact bytes, header policies and unwrapped values.
    #[test]
    fn redirected_rows_preserve_tabs_and_headers() {
        for header in [true, false] {
            let mut bytes = Vec::new();
            write_rows(
                &mut bytes,
                ["Name", "Source", "Revision"],
                [["extra", "C:\\a long path\\bucket", "local"].map(str::to_owned)],
                header,
                TableOutput::Plain,
            )
            .unwrap();
            let expected = if header {
                "Name\tSource\tRevision\nextra\tC:\\a long path\\bucket\tlocal\n"
            } else {
                "extra\tC:\\a long path\\bucket\tlocal\n"
            };
            assert_eq!(bytes, expected.as_bytes());
        }
    }

    /// Empty selections produce neither a table header nor an extra newline.
    #[test]
    fn empty_rows_produce_nothing() {
        for output in [TableOutput::Plain, TableOutput::Terminal { columns: 80 }] {
            let mut bytes = Vec::new();
            write_rows(&mut bytes, ["Name"], [], true, output).unwrap();
            assert!(bytes.is_empty());
        }
    }

    /// Width zero or very small widths keep all fields using the minimum table width.
    #[test]
    fn tiny_widths_keep_every_column() {
        for columns in [0, 1, 7] {
            let mut bytes = Vec::new();
            write_rows(
                &mut bytes,
                ["A", "B", "C"],
                [["a", "b", "c"].map(str::to_owned)],
                false,
                TableOutput::Terminal { columns },
            )
            .unwrap();
            assert_eq!(String::from_utf8(bytes).unwrap(), "A  B  C\na  b  c\n");
        }
    }

    /// Unicode widths keep columns aligned and line breaks retain every line of a cell.
    #[test]
    fn unicode_and_multiline_cells_align() {
        let mut bytes = Vec::new();
        write_rows(
            &mut bytes,
            ["Name", "Version"],
            [
                ["工具工具", "nightly\nnext"].map(str::to_owned),
                ["short", "1\u{301}"].map(str::to_owned),
            ],
            false,
            TableOutput::Terminal { columns: 80 },
        )
        .unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(
            console::measure_text_width(lines[0].split("Version").next().unwrap()),
            10
        );
        assert_eq!(
            console::measure_text_width(lines[1].split("nightly").next().unwrap()),
            10
        );
        assert_eq!(lines[2], "          next");
        assert!(text.contains("1\u{301}"));
    }

    /// Narrow layouts wrap full paths and revisions rather than dropping their suffixes.
    #[test]
    fn narrow_rows_wrap_without_truncating() {
        let source = "https://example.test/long-bucket-source";
        let revision = "abcdef0123456789";
        for columns in [20, 40, 80] {
            let mut bytes = Vec::new();
            write_rows(
                &mut bytes,
                ["Name", "Source", "Revision"],
                [["extras", source, revision].map(str::to_owned)],
                true,
                TableOutput::Terminal { columns },
            )
            .unwrap();
            let text = String::from_utf8(bytes).unwrap();
            for line in text.lines() {
                assert!(console::measure_text_width(line) <= columns, "{line:?}");
                assert!(!line.ends_with(' '), "{line:?}");
            }
            let mut actual: Vec<_> = text
                .chars()
                .filter(|character| !character.is_whitespace())
                .collect();
            let mut expected: Vec<_> = format!("NameSourceRevisionextras{source}{revision}")
                .chars()
                .collect();
            actual.sort_unstable();
            expected.sort_unstable();
            assert_eq!(actual, expected, "{text}");
            assert!(!text.contains('…'));
        }
    }

    /// Writer failures reach the entry point's existing broken-pipe policy.
    #[test]
    fn output_errors_are_propagated() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        for output in [TableOutput::Plain, TableOutput::Terminal { columns: 80 }] {
            let error =
                write_rows(&mut Broken, ["Name"], [["bat".to_owned()]], false, output).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        }
    }
}
```

`PriorityMax` matters here. With the library's default width-reduction strategy,
a narrow table can reduce earlier columns to zero. Reducing the widest column
first and enforcing the width floor prevents that for these two/three-column
layouts. Removing the last column's padding avoids an unnecessary final gap.
Trimming rendered line ends removes the alignment fill in the last column.
Neither operation changes redirected content.

## 3. Wire the three commands

In `crates/dokan-cli/src/commands/install.rs`, replace the complete `list`
function with this. Filtering happens before the renderer sees any rows, so
hidden packages cannot inflate column widths. The row adapter moves just the
displayed fields and does not clone the installed manifests.

```rust
/// Align installed packages on terminals while retaining redirected records.
pub(crate) fn list(path: Option<PathBuf>, query: Option<String>) -> Result<(), CliError> {
    let installed = root(path)?.list()?;
    let query = query
        .map(|query| query.to_ascii_lowercase())
        .unwrap_or_default();
    let output = crate::table::stdout_output();
    let mut stdout = io::stdout().lock();
    let rows = installed
        .into_iter()
        .filter(|package| package.record.name.contains(&query))
        .map(|package| {
            [
                package.record.name,
                package.record.version,
                package.record.architecture.as_str().to_owned(),
            ]
        });
    crate::table::write_rows(
        &mut stdout,
        ["Name", "Version", "Architecture"],
        rows,
        false,
        output,
    )?;

    Ok(())
}
```

In `crates/dokan-cli/src/commands/bucket.rs`, replace the existing early
`BucketAction::Known` block with this. Keep it before `store(root)?`:

```rust
    if matches!(args.action, BucketAction::Known) {
        let output = crate::table::stdout_output();
        let mut out = io::stdout().lock();
        crate::table::write_rows(
            &mut out,
            ["Name", "Source"],
            KNOWN_BUCKETS
                .iter()
                .map(|(name, url)| [name.to_string(), url.to_string()]),
            false,
            output,
        )?;
        return Ok(());
    }
```

Replace the `BucketAction::List` match arm with this. Keep the empty-result
message and the Git/local source selection unchanged:

```rust
        BucketAction::List => {
            let records = store.list()?;
            if records.is_empty() {
                writeln!(
                    out,
                    "No buckets registered. Add one with 'dokan bucket add main'."
                )?;
            } else {
                let output = crate::table::stdout_output();
                let rows = records.into_iter().map(|record| {
                    let source = match record.source {
                        BucketSource::Git { repository } => repository,
                        BucketSource::Local { path } => path,
                    };
                    [
                        record.name,
                        dunce::simplified(&source).display().to_string(),
                        record.revision.unwrap_or_else(|| "local".to_owned()),
                    ]
                });
                crate::table::write_rows(
                    &mut out,
                    ["Name", "Source", "Revision"],
                    rows,
                    true,
                    output,
                )?;
            }
        }
```

No changes are needed in the progress module, core types, parser, search, info,
or cat. Do not add `Tabled` derives to core storage models. The CLI owns the
displayed columns and presentation policy.

## 4. Validate and apply deliberately

The renderer has seven deterministic tests for measured alignment, exact plain
output with/without headers, empty selections, Unicode and multiline cells,
narrow layouts, tiny widths and writer failures. Existing CLI integrations
exercise redirected command output, path formatting, filtering and root behavior.

After applying the code, run from the active workspace:

```powershell
cargo +nightly fmt --all --check
cargo +1.90.0 check --workspace --all-targets --locked --offline
cargo build --workspace --locked --offline
cargo test -p dokan-cli --locked --offline
cargo clippy -p dokan-cli --all-targets --locked --offline -- -D warnings
```

Build both executables before the native CLI integration test. Its fixture needs
`dokan-shim.exe` beside `dokan.exe`. Use owned temporary roots for any command
smoke tests, following `CONTRIBUTING.md`. Do not use an existing Scoop root.
Manually check `list`, `bucket list` and `bucket known` in a terminal, then with
stdout redirected, and then with only stderr redirected. Keep root, ordering,
full revision and path assertions from the current suite.

The local reference kit is ignored scratch material:

- `work/read-only-tables/reference/` contains the fully wired CLI and a separate lockfile.
- `work/read-only-tables/table.rs` is the shared module used by the small demo.
- `work/read-only-tables/harness/` previews layouts without opening package storage.
- `work/read-only-tables/implementation.patch` contains the code/dependency changes.

Preview and test the fixture demo from the repository root:

```powershell
cargo +1.90.0 test --manifest-path work/read-only-tables/harness/Cargo.toml --locked --offline
cargo +1.90.0 run --manifest-path work/read-only-tables/harness/Cargo.toml --locked --offline -- --terminal 80
cargo +1.90.0 run --manifest-path work/read-only-tables/harness/Cargo.toml --locked --offline -- --terminal 40
cargo +1.90.0 run --manifest-path work/read-only-tables/harness/Cargo.toml --locked --offline -- --plain
```

The demo's forced modes exist only for the scratch preview. Actual commands
always select their format from stdout. The preview includes one blank separator
between its two sample tables, which the actual commands do not add.

To use the optional patch instead of copying the snippets, review it and run
`git apply --check work/read-only-tables/implementation.patch` first. It was built
against `464da79`, so recheck if the CLI changes. The patch includes the dependency
lock entries and the seven tests. Applying it is an explicit manual step, not
something this guide has done to the active CLI.

Validation of the reference on Windows, 2026-10-26:

- 76 CLI tests passed on Rust 1.90, including the seven renderer tests.
- The isolated demo's seven renderer tests passed on Rust 1.90.
- Rust 1.90 checked all CLI targets.
- Strict CLI Clippy passed on the installed default toolchain.
- Formatting checks passed for the reference and demo.

Update the pending read-only-table item in `TODO.md` only after the active CLI
has the changes and the checks pass. Update the README's current behavior then.
The guide and scratch implementation alone do not make the feature implemented.
