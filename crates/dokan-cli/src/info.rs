use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
    path::{Path, PathBuf},
};

use console::Style;
use dokan_core::{InstallationInfo, InstalledPackage, ManifestInfo, compare_versions};

pub(crate) struct InfoDetails<'a> {
    pub source: &'a str,
    pub manifest_path: &'a Path,
    pub verbose: bool,
    pub installed: Option<&'a InstalledPackage>,
    pub root: Option<&'a Path>,
    pub cached_bytes: Option<u64>,
    pub modified: Option<dokan_core::Timestamp>,
}

struct Row {
    label: &'static str,
    value: String,
}

/// Render aligned label/value rows with the same terminal treatment as `dokan info`.
pub(crate) fn render_summary_rows(
    out: &mut impl Write,
    rows: &[(&'static str, String)],
    columns: usize,
    colors: bool,
) -> io::Result<()> {
    let rows = rows
        .iter()
        .map(|(label, value)| Row {
            label,
            value: value.clone(),
        })
        .collect::<Vec<_>>();
    render_rows(out, &rows, columns, colors)
}

/// Render a Scoop-style summary without evaluating recipe values or writing tables.
pub(crate) fn render_info(
    out: &mut impl Write,
    info: &ManifestInfo,
    details: InfoDetails<'_>,
    columns: usize,
    colors: bool,
) -> io::Result<()> {
    let mut rows = Vec::new();
    rows.push(Row {
        label: "Name",
        value: info.name.clone(),
    });
    if let Some(description) = info
        .description
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        rows.push(Row {
            label: "Description",
            value: description.to_owned(),
        });
    }

    let installed_version = details
        .installed
        .map(|package| package.record.version.as_str());
    rows.push(Row {
        label: "Version",
        value: version_text(installed_version, &info.version),
    });
    rows.push(Row {
        label: "Source",
        value: details.source.to_owned(),
    });
    if let Some(homepage) = info.homepage.as_deref().filter(|value| !value.is_empty()) {
        rows.push(Row {
            label: "Website",
            value: homepage.trim_end_matches('/').to_owned(),
        });
    }
    if let Some(license) = &info.license {
        let value = match (&license.url, details.verbose) {
            (Some(url), true) => format!("{} ({url})", license.identifier),
            (None, true) if is_spdx_identifier(&license.identifier) => format!(
                "{} (https://spdx.org/licenses/{}.html)",
                license.identifier, license.identifier
            ),
            _ => license.identifier.clone(),
        };
        rows.push(Row {
            label: "License",
            value,
        });
    }
    if let Some(modified) = details.modified {
        rows.push(Row {
            label: "Updated at",
            value: crate::table::updated_stamp(Some(modified)),
        });
    }

    if let Some(package) = details.installed {
        let scope = if package.record.scope == dokan_core::InstallScope::Global {
            " (global)"
        } else {
            ""
        };
        rows.push(Row {
            label: "Installed",
            value: format!(
                "{} ({}){scope}",
                package.record.version,
                package.record.architecture.as_str()
            ),
        });
        if details.verbose {
            rows.push(Row {
                label: "Install path",
                value: display_path(&package.prefix),
            });
        }
    }

    let binaries = binaries(info);
    add_row(&mut rows, "Binaries", binaries);

    let environment = environment(info, details.root, details.installed, details.verbose);
    add_row(&mut rows, "Environment", environment);

    let paths = added_paths(info, details.root, details.installed, details.verbose);
    add_row(&mut rows, "Path added", paths);

    let shortcuts = shortcuts(info);
    add_row(&mut rows, "Shortcuts", shortcuts);

    if !info.dependencies.is_empty() {
        rows.push(Row {
            label: "Dependencies",
            value: info.dependencies.join(" | "),
        });
    }
    let suggestions = info
        .suggestions
        .values()
        .flatten()
        .cloned()
        .collect::<Vec<_>>()
        .join(" | ");
    add_row(&mut rows, "Suggestions", suggestions);

    let persist = info
        .persist
        .iter()
        .map(|mapping| format!("{} -> {}", mapping.source, mapping.target))
        .collect::<Vec<_>>()
        .join(" | ");
    add_row(&mut rows, "Persist", persist);

    if details.verbose {
        if let Some(bytes) = details.cached_bytes.filter(|bytes| *bytes > 0) {
            rows.push(Row {
                label: "Cached downloads",
                value: human_size(bytes),
            });
        }
        rows.push(Row {
            label: "Manifest",
            value: display_path(details.manifest_path),
        });
        add_verbose_details(&mut rows, info);
    }
    if !info.script_hooks.is_empty() {
        rows.push(Row {
            label: "Script hooks",
            value: info.script_hooks.join(" | "),
        });
    }
    if details.verbose && !info.unknown_fields.is_empty() {
        rows.push(Row {
            label: "Unknown fields",
            value: info.unknown_fields.join(" | "),
        });
    }
    if !info.notes.is_empty() {
        rows.push(Row {
            label: "Notes",
            value: expand_roots(
                &info.notes.join("\n"),
                &info.name,
                details.root,
                details.installed,
                details.verbose,
            ),
        });
    }

    render_rows(out, &rows, columns, colors)
}

/// Report an update only when Dokan can compare both version strings.
fn version_text(installed: Option<&str>, candidate: &str) -> String {
    let Some(installed) = installed else {
        return candidate.to_owned();
    };
    if compare_versions(installed, candidate).is_ok_and(|ordering| ordering.is_gt()) {
        format!("{installed} (Update to {candidate} available)")
    } else {
        candidate.to_owned()
    }
}

/// Keep generated SPDX links limited to URL-safe identifier spellings.
fn is_spdx_identifier(identifier: &str) -> bool {
    !identifier.is_empty()
        && identifier
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".+-".contains(&byte))
}

/// Collapse inherited architecture entries while retaining architecture-only binaries.
fn binaries(info: &ManifestInfo) -> String {
    let mut values = BTreeMap::<String, BTreeSet<String>>::new();
    for (architecture, installation) in &info.installation {
        for binary in &installation.binaries {
            let name = binary
                .alias
                .as_deref()
                .map(|alias| {
                    Path::new(&binary.path)
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .map_or_else(
                            || alias.to_owned(),
                            |extension| format!("{alias}.{extension}"),
                        )
                })
                .unwrap_or_else(|| binary.path.clone());
            values.entry(name).or_default().insert(architecture.clone());
        }
    }
    render_arch_values(values).join(" | ")
}

/// Show authored environment values with only documented root tokens substituted.
fn environment(
    info: &ManifestInfo,
    root: Option<&Path>,
    installed: Option<&InstalledPackage>,
    verbose: bool,
) -> String {
    let mut values = BTreeMap::<(String, String), BTreeSet<String>>::new();
    for (architecture, installation) in &info.installation {
        for (name, value) in &installation.env_set {
            values
                .entry((
                    name.clone(),
                    expand_roots(value, &info.name, root, installed, verbose),
                ))
                .or_default()
                .insert(architecture.clone());
        }
    }
    values
        .into_iter()
        .map(|((name, value), architectures)| {
            format!("{name}{} = {value}", architecture_suffix(&architectures))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Summarize PATH additions without evaluating recipe expressions.
fn added_paths(
    info: &ManifestInfo,
    root: Option<&Path>,
    installed: Option<&InstalledPackage>,
    verbose: bool,
) -> String {
    let mut values = BTreeMap::<String, BTreeSet<String>>::new();
    for (architecture, installation) in &info.installation {
        for path in &installation.env_add_path {
            values
                .entry(expand_roots(path, &info.name, root, installed, verbose))
                .or_default()
                .insert(architecture.clone());
        }
    }
    render_arch_values(values).join("\n")
}

/// Collapse duplicate shortcut declarations inherited by architecture branches.
fn shortcuts(info: &ManifestInfo) -> String {
    let mut values = BTreeMap::<String, BTreeSet<String>>::new();
    for (architecture, installation) in &info.installation {
        for shortcut in &installation.shortcuts {
            values
                .entry(shortcut.name.clone())
                .or_default()
                .insert(architecture.clone());
        }
    }
    render_arch_values(values).join(" | ")
}

/// Replace directory variables with placeholders or explicit selected-root paths.
fn expand_roots(
    value: &str,
    package: &str,
    root: Option<&Path>,
    installed: Option<&InstalledPackage>,
    verbose: bool,
) -> String {
    let replacement = |path: PathBuf| {
        if verbose {
            display_path(&path)
        } else {
            "<root>".to_owned()
        }
    };
    let dir = installed
        .map(|package| package.prefix.clone())
        .or_else(|| root.map(|root| root.join("apps").join(package).join("current")))
        .map(replacement)
        .unwrap_or_else(|| "<root>".to_owned());
    let original_dir = installed
        .map(|package| package.payload.clone())
        .map(replacement)
        .unwrap_or_else(|| dir.clone());
    let persist_dir = installed
        .and_then(|package| package.prefix.parent())
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(|apps| apps.join("persist"))
        .or_else(|| root.map(|root| root.join("persist")))
        .map(replacement)
        .unwrap_or_else(|| "<root>".to_owned());

    value
        .replace("$original_dir", &original_dir)
        .replace("$persist_dir", &persist_dir)
        .replace("$dir", &dir)
}

/// Add recipe details that are useful for diagnosis but noisy in the summary.
fn add_verbose_details(rows: &mut Vec<Row>, info: &ManifestInfo) {
    let mut downloads = BTreeMap::<String, BTreeSet<String>>::new();
    for (architecture, download) in &info.downloads {
        for url in &download.urls {
            downloads
                .entry(url.clone())
                .or_default()
                .insert(architecture.clone());
        }
    }
    for (url, architectures) in downloads {
        rows.push(Row {
            label: "Download",
            value: format!("[{}] {url}", architecture_names(&architectures)),
        });
    }

    let extract_dirs = collect_architecture_values(info, |installation| &installation.extract_dir);
    add_installation_details(rows, "Extract directory", extract_dirs);
    let extract_to = collect_architecture_values(info, |installation| &installation.extract_to);
    add_installation_details(rows, "Extract destination", extract_to);
}

/// Collect each effective extraction setting once with all branches that use it.
fn collect_architecture_values(
    info: &ManifestInfo,
    select: impl Fn(&InstallationInfo) -> &[String],
) -> BTreeMap<(usize, String), BTreeSet<String>> {
    let mut values = BTreeMap::<(usize, String), BTreeSet<String>>::new();
    for (architecture, installation) in &info.installation {
        for (index, value) in select(installation).iter().enumerate() {
            values
                .entry((index, value.clone()))
                .or_default()
                .insert(architecture.clone());
        }
    }
    values
}

/// Render extraction settings while keeping their architecture and archive slot.
fn add_installation_details(
    rows: &mut Vec<Row>,
    label: &'static str,
    values: BTreeMap<(usize, String), BTreeSet<String>>,
) {
    rows.extend(
        values
            .into_iter()
            .map(|((index, value), architectures)| Row {
                label,
                value: format!(
                    "[{}, archive {}] {value}",
                    architecture_names(&architectures),
                    index + 1
                ),
            }),
    );
}

/// Omit optional summary fields when their normalized value is empty.
fn add_row(rows: &mut Vec<Row>, label: &'static str, value: String) {
    if !value.is_empty() {
        rows.push(Row { label, value });
    }
}

/// Show architecture tags only when no generic declaration supplies the value.
fn render_arch_values(values: BTreeMap<String, BTreeSet<String>>) -> Vec<String> {
    values
        .into_iter()
        .map(|(value, architectures)| format!("{value}{}", architecture_suffix(&architectures)))
        .collect()
}

/// Format non-generic architectures associated with one unique value.
fn architecture_suffix(architectures: &BTreeSet<String>) -> String {
    if architectures.contains("default") {
        String::new()
    } else {
        format!(
            " ({})",
            architectures.iter().cloned().collect::<Vec<_>>().join(", ")
        )
    }
}

/// Show `default` when a generic setting is inherited by architecture branches.
fn architecture_names(architectures: &BTreeSet<String>) -> String {
    if architectures.contains("default") {
        "default".to_owned()
    } else {
        architectures.iter().cloned().collect::<Vec<_>>().join(", ")
    }
}

/// Align labels and wrap values, keeping continuation lines under the value column.
fn render_rows(out: &mut impl Write, rows: &[Row], columns: usize, colors: bool) -> io::Result<()> {
    let label_width = rows
        .iter()
        .map(|row| console::measure_text_width(row.label))
        .max()
        .unwrap_or(0);
    let label_style = Style::new().bold().green().force_styling(colors);
    let separator_width = label_width + 3;
    let value_width = columns.saturating_sub(separator_width).max(12);

    for row in rows {
        if columns <= separator_width + 12 {
            writeln!(out, "{}:", label_style.apply_to(row.label))?;
            let width = columns.saturating_sub(2).max(1);
            for line in wrap_value(&row.value, width) {
                writeln!(out, "  {line}")?;
            }
            continue;
        }
        let label_padding = label_width.saturating_sub(console::measure_text_width(row.label));
        let prefix = format!(
            "{}{} : ",
            label_style.apply_to(row.label),
            " ".repeat(label_padding)
        );
        let continuation = " ".repeat(separator_width);
        let lines = wrap_value(&row.value, value_width);
        if let Some((first, rest)) = lines.split_first() {
            writeln!(out, "{prefix}{first}")?;
            for line in rest {
                writeln!(out, "{continuation}{line}")?;
            }
        }
    }
    Ok(())
}

/// Wrap on whitespace first and split long URLs or paths only when required.
fn wrap_value(value: &str, width: usize) -> Vec<String> {
    let mut result = Vec::new();
    for paragraph in value.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let separator = usize::from(!line.is_empty());
            if !line.is_empty()
                && console::measure_text_width(&line)
                    + separator
                    + console::measure_text_width(word)
                    > width
            {
                result.push(std::mem::take(&mut line));
            }
            if console::measure_text_width(word) > width {
                if !line.is_empty() {
                    result.push(std::mem::take(&mut line));
                }
                let mut part = String::new();
                for character in word.chars() {
                    if !part.is_empty()
                        && console::measure_text_width(&part)
                            + console::measure_text_width(&character.to_string())
                            > width
                    {
                        result.push(std::mem::take(&mut part));
                    }
                    part.push(character);
                }
                line = part;
            } else {
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
        }
        result.push(line);
    }
    result
}

/// Keep ordinary Windows paths readable without changing the stored path.
fn display_path(path: &Path) -> String {
    dunce::simplified(path).display().to_string()
}

/// Format cache bytes with the binary units used by cache listings.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// Read-only package summary rendering must preserve literals and wrap values.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_align_labels_wrap_long_values_and_keep_redirects_unstyled() {
        let rows = [
            Row {
                label: "Name",
                value: "bat".to_owned(),
            },
            Row {
                label: "Description",
                value: "A cat clone with long details".to_owned(),
            },
        ];
        let mut output = Vec::new();
        render_rows(&mut output, &rows, 34, false).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.starts_with("Name        : bat\n"), "{output}");
        assert!(
            output.contains("Description : A cat clone with\n"),
            "{output}"
        );
        assert!(output.contains("              long details\n"), "{output}");
        assert!(!output.contains('\x1b'), "{output}");
    }

    #[test]
    fn labels_use_bold_green_styling_when_enabled() {
        let rows = [Row {
            label: "Name",
            value: "bat".to_owned(),
        }];
        let mut output = Vec::new();
        render_rows(&mut output, &rows, 80, true).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("\x1b[32m"), "{output:?}");
        assert!(output.contains("\x1b[1m"), "{output:?}");
        assert!(output.contains("Name"), "{output:?}");
    }

    #[test]
    fn narrow_terminals_put_the_label_above_the_wrapped_value() {
        let rows = [Row {
            label: "Description",
            value: "a very long description".to_owned(),
        }];
        let mut output = Vec::new();
        render_rows(&mut output, &rows, 20, false).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.starts_with("Description:\n"), "{output}");
        assert!(
            output.contains("  a very long\n  description\n"),
            "{output}"
        );
    }

    #[test]
    fn wraps_unbroken_urls_and_preserves_explicit_line_breaks() {
        assert_eq!(
            wrap_value("abcdefghi\nsecond line", 4),
            ["abcd", "efgh", "i", "seco", "nd", "line"]
        );
    }

    #[test]
    fn version_notice_only_appears_for_a_confirmed_newer_candidate() {
        assert_eq!(
            version_text(Some("1.0"), "2.0"),
            "1.0 (Update to 2.0 available)"
        );
        assert_eq!(version_text(Some("2.0"), "1.0"), "1.0");
        assert_eq!(version_text(Some("nightly"), "nightly"), "nightly");
        assert_eq!(version_text(Some("nightly"), "2.0"), "2.0");
    }

    #[test]
    fn inherited_values_are_not_repeated_but_overrides_are_labeled() {
        let values = BTreeMap::from([
            (
                "tool.exe".to_owned(),
                BTreeSet::from(["default".to_owned(), "64bit".to_owned()]),
            ),
            (
                "tool-arm.exe".to_owned(),
                BTreeSet::from(["arm64".to_owned()]),
            ),
        ]);
        assert_eq!(
            render_arch_values(values),
            ["tool-arm.exe (arm64)", "tool.exe"]
        );
    }

    #[test]
    fn arbitrary_license_strings_do_not_get_fabricated_spdx_links() {
        assert!(is_spdx_identifier("Apache-2.0"));
        assert!(!is_spdx_identifier("https://example.invalid/license"));
        assert!(!is_spdx_identifier("Custom License"));
    }
}
