use std::{
    collections::HashSet,
    ffi::OsStr,
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

use console::Style;
use dokan_core::{
    ArtifactCache, CatalogLimits, InstallStore, InstalledPackage, KNOWN_BUCKETS, LoadedManifest,
    PackageSpec,
};

use crate::{
    cli::{AppArgs, DependsArgs, InfoArgs},
    commands::{complete, warnings},
    error::CliError,
    info::render_info,
    root::store,
    table,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct BucketColor {
    rgb: [u8; 3],
    color256: u8,
}

const BUCKET_COLORS: [BucketColor; 10] = [
    BucketColor {
        rgb: [80, 160, 255],
        color256: 33,
    },
    BucketColor {
        rgb: [255, 145, 55],
        color256: 208,
    },
    BucketColor {
        rgb: [190, 120, 255],
        color256: 135,
    },
    BucketColor {
        rgb: [70, 210, 125],
        color256: 46,
    },
    BucketColor {
        rgb: [255, 90, 100],
        color256: 196,
    },
    BucketColor {
        rgb: [240, 205, 65],
        color256: 220,
    },
    BucketColor {
        rgb: [65, 205, 220],
        color256: 51,
    },
    BucketColor {
        rgb: [240, 105, 210],
        color256: 201,
    },
    BucketColor {
        rgb: [105, 185, 235],
        color256: 75,
    },
    BucketColor {
        rgb: [235, 165, 80],
        color256: 214,
    },
];
const CUSTOM_BUCKET_COLOR: BucketColor = BucketColor {
    rgb: [155, 160, 170],
    color256: 244,
};

/// Give known Scoop buckets stable distinct colors and custom buckets one neutral color.
fn bucket_color(bucket: &str) -> BucketColor {
    KNOWN_BUCKETS
        .iter()
        .position(|(name, _)| name.eq_ignore_ascii_case(bucket))
        .and_then(|index| BUCKET_COLORS.get(index).copied())
        .unwrap_or(CUSTOM_BUCKET_COLOR)
}

pub(super) fn bucket_label(bucket: &str, colors: bool, truecolor: bool) -> String {
    if !colors {
        return bucket.to_owned();
    }
    let color = bucket_color(bucket);
    if truecolor {
        format!(
            "\x1b[38;2;{};{};{}m{}\x1b[0m",
            color.rgb[0], color.rgb[1], color.rgb[2], bucket
        )
    } else {
        Style::new()
            .color256(color.color256)
            .force_styling(true)
            .apply_to(bucket)
            .to_string()
    }
}

pub(super) fn terminal_supports_truecolor() -> bool {
    terminal_supports_truecolor_from(
        std::env::var("COLORTERM").ok().as_deref(),
        std::env::var("TERM").ok().as_deref(),
        std::env::var_os("WT_SESSION").is_some(),
    )
}

fn terminal_supports_truecolor_from(
    color_term: Option<&str>,
    term: Option<&str>,
    windows_terminal: bool,
) -> bool {
    windows_terminal
        || color_term.is_some_and(|value| {
            value.eq_ignore_ascii_case("truecolor") || value.eq_ignore_ascii_case("24bit")
        })
        || term.is_some_and(|value| {
            let value = value.to_ascii_lowercase();
            value.contains("truecolor") || value.contains("24bit") || value.ends_with("-direct")
        })
}

pub(crate) fn search(
    root: Option<PathBuf>,
    query: Option<String>,
    json: bool,
) -> Result<(), CliError> {
    let buckets = store(root.clone())?;
    let cached = buckets.search_cached(query.as_deref(), CatalogLimits::default())?;
    warnings(cached.notices)?;
    let report = cached.report;
    let incomplete = !report.errors.is_empty();

    let mut out = io::stdout().lock();

    // Colors follow console's stdout detection, honoring NO_COLOR and CLICOLOR.
    let colors = io::stdout().is_terminal() && console::colors_enabled();
    let truecolor = colors && terminal_supports_truecolor();
    let installed = if json {
        HashSet::new()
    } else {
        let root = crate::root::path(root)?;
        InstallStore::list_readonly(&root)?
            .into_iter()
            .filter_map(|package| {
                package.record.bucket.map(|bucket| {
                    (
                        bucket.to_ascii_lowercase(),
                        package.record.name.to_ascii_lowercase(),
                    )
                })
            })
            .collect()
    };

    let output = (|| -> Result<(), CliError> {
        if json {
            let errors: Vec<_> = report.errors.iter().map(ToString::to_string).collect();
            serde_json::to_writer_pretty(
                &mut out,
                &serde_json::json!({"schema_version": 1, "matches": report.matches, "errors": errors}),
            )?;
        } else if report.matches.is_empty() && !incomplete && buckets.list()?.is_empty() {
            writeln!(out, "{}", super::bucket::NO_BUCKETS)?;
        } else if report.matches.is_empty() {
            writeln!(out, "No matching packages in registered buckets.")?;
        } else {
            let name_style = Style::new().bold().force_styling(colors);
            let version_style = Style::new().green().force_styling(colors);
            let dim_style = Style::new().dim().force_styling(colors);
            let installed_style = Style::new().green().force_styling(colors);

            for item in &report.matches {
                let bins = if item.binaries.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", item.binaries.join(", "))
                };
                let installed_marker = if installed.contains(&(
                    item.id.bucket().to_ascii_lowercase(),
                    item.id.name().to_ascii_lowercase(),
                )) {
                    format!(" {}", installed_style.apply_to("(Installed)"))
                } else {
                    String::new()
                };

                writeln!(
                    out,
                    "{}/{} {}{}{}",
                    bucket_label(item.id.bucket(), colors, truecolor),
                    name_style.apply_to(item.id.name()),
                    version_style.apply_to(&item.version),
                    bins,
                    installed_marker,
                )?;

                if let Some(description) = &item.description {
                    writeln!(out, "  {}", dim_style.apply_to(description))?;
                }
            }
        }

        for error in report.errors {
            writeln!(io::stderr().lock(), "warning: {error}")?;
        }

        Ok(())
    })();

    complete(output, incomplete.then_some(CliError::IncompleteSearch))
}

pub(super) struct Recipe {
    pub manifest: LoadedManifest,
    pub path: PathBuf,
    pub(super) bucket: Option<String>,
}

/// Identify local manifest paths so file operands are not parsed as package specs.
pub(super) fn local_manifest_operand(text: &str) -> bool {
    let path = Path::new(text);
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        || path.is_absolute()
        || text.starts_with('.')
        || text.contains('\\')
}

/// Parse an optional `APP@VERSION` or `BUCKET/APP@VERSION` operand while rejecting invalid versions.
pub(super) fn parse_versioned_operand(text: &str) -> Result<Option<(PackageSpec, &str)>, CliError> {
    if local_manifest_operand(text) || text.contains("://") {
        return Ok(None);
    }
    let Some((package, version)) = text.split_once('@') else {
        return Ok(None);
    };
    if version.is_empty() {
        return Err(dokan_core::InstallError::Options {
            reason: "package version must not be empty",
        }
        .into());
    }
    if version.trim() != version || version.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(dokan_core::InstallError::Options {
            reason: "package version is invalid",
        }
        .into());
    }
    let spec: PackageSpec = package.parse()?;
    Ok(Some((spec, version)))
}

pub(super) fn recipe(root: Option<PathBuf>, app: &OsStr) -> Result<Recipe, CliError> {
    let path = Path::new(app);
    let text = app.to_str();
    if text.is_some_and(|s| s.contains("://")) {
        return Err(CliError::RemoteManifest);
    }

    let local = text.map_or_else(
        || {
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                || path.is_absolute()
        },
        local_manifest_operand,
    );
    if local {
        let manifest = LoadedManifest::from_path(path)?;
        return Ok(Recipe {
            manifest,
            path: path.to_owned(),
            bucket: None,
        });
    }

    let request = text.ok_or(CliError::PackageNameEncoding)?.parse()?;
    let package = store(root)?.repository()?.load(&request)?;

    // Move the loaded manifest rather than read/parse its source again.
    let (id, path, manifest) = package.into_parts();
    Ok(Recipe {
        manifest,
        path,
        bucket: Some(id.bucket().to_owned()),
    })
}

/// Render a read-only package summary or versioned metadata JSON.
pub(crate) fn info(root: Option<PathBuf>, args: InfoArgs) -> Result<(), CliError> {
    let recipe = recipe(root.clone(), &args.app)?;
    let info = recipe.manifest.info();
    let mut out = io::stdout().lock();

    if args.json {
        serde_json::to_writer_pretty(
            &mut out,
            &serde_json::json!({"schema_version": 1, "source": {"bucket": recipe.bucket, "path": recipe.path}, "manifest": info}),
        )?;
        writeln!(out)?;
    } else {
        let selected_root = crate::root::path(root).ok();
        let user_installed = selected_root
            .as_deref()
            .map(|root| installed_package(root, &recipe))
            .transpose()?
            .flatten();
        let (installed, installed_root) = if let Some(package) = user_installed {
            (Some(package), selected_root)
        } else if let Some((global_root, _)) = crate::scope::global_packages_readonly() {
            (installed_package(&global_root, &recipe)?, Some(global_root))
        } else {
            (None, selected_root)
        };
        let cached_bytes = if args.verbose {
            installed_root
                .as_deref()
                .map(|root| cached_bytes(root, &info.name, &info.version))
                .transpose()?
                .flatten()
        } else {
            None
        };
        let modified = fs::metadata(&recipe.path)
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|time| dokan_core::Timestamp::try_from(time).ok());
        let manifest_path = fs::canonicalize(&recipe.path).unwrap_or_else(|_| recipe.path.clone());
        let source = recipe.bucket.as_deref().unwrap_or("local manifest");
        let output = crate::table::stdout_output();
        let terminal = output.is_terminal();
        let columns = output.summary_width();
        render_info(
            &mut out,
            &info,
            crate::info::InfoDetails {
                source,
                manifest_path: &manifest_path,
                verbose: args.verbose,
                installed: installed.as_ref(),
                root: installed_root.as_deref(),
                cached_bytes,
                modified,
            },
            columns,
            terminal && console::colors_enabled(),
        )?;
    }

    Ok(())
}

/// Match installed state to this exact bucket recipe or canonical local source.
fn installed_package(root: &Path, recipe: &Recipe) -> Result<Option<InstalledPackage>, CliError> {
    let packages = InstallStore::list_readonly(root)?;
    Ok(packages.into_iter().find(|package| {
        package
            .record
            .name
            .eq_ignore_ascii_case(recipe.manifest.name())
            && match (package.record.bucket.as_deref(), recipe.bucket.as_deref()) {
                (Some(installed), Some(source)) => installed.eq_ignore_ascii_case(source),
                (None, None) => same_path(&package.record.source_manifest, &recipe.path),
                _ => false,
            }
    }))
}

/// Canonical comparison keeps relative local manifest operands source-aware.
fn same_path(left: &Path, right: &Path) -> bool {
    fs::canonicalize(left)
        .ok()
        .zip(fs::canonicalize(right).ok())
        .is_some_and(|(left, right)| left == right)
}

/// Sum only cached blobs attributed to this recipe version.
fn cached_bytes(root: &Path, package: &str, version: &str) -> Result<Option<u64>, CliError> {
    let entries = ArtifactCache::show(&root.join("cache"), &[package.to_owned()])?;
    let bytes = entries
        .iter()
        .filter(|entry| {
            entry.references.iter().any(|reference| {
                reference.app.eq_ignore_ascii_case(package) && reference.version == version
            })
        })
        .map(|entry| entry.bytes)
        .sum::<u64>();
    Ok((bytes > 0).then_some(bytes))
}

pub(crate) fn cat(root: Option<PathBuf>, args: AppArgs) -> Result<(), CliError> {
    let recipe = recipe(root, &args.app)?;
    let mut out = io::stdout().lock();

    serde_json::to_writer_pretty(&mut out, recipe.manifest.document())?;
    writeln!(out)?;

    Ok(())
}

/// Resolve and print transitive dependencies in dependency-first order.
pub(crate) fn depends(root: Option<PathBuf>, args: DependsArgs) -> Result<(), CliError> {
    let recipe = recipe(root.clone(), &args.app)?;
    let requested = recipe
        .manifest
        .manifest()
        .depends
        .as_ref()
        .map(|dependencies| dependencies.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|dependency| dependency.parse::<PackageSpec>())
        .collect::<Result<Vec<_>, _>>()?;
    let rows = if requested.is_empty() {
        Vec::new()
    } else {
        let repository = crate::root::store(root)?.repository()?;
        repository
            .resolve(&requested)?
            .packages()
            .iter()
            .map(|package| {
                [
                    package.id().bucket().to_owned(),
                    package.id().name().to_owned(),
                ]
            })
            .collect()
    };
    table::write_rows(
        &mut io::stdout().lock(),
        ["Source", "Name"],
        rows,
        table::stdout_output(),
    )?;
    Ok(())
}

/// Validate a manifest homepage before passing it to the operating-system browser.
fn homepage_url(package: &str, homepage: Option<&str>) -> Result<url::Url, CliError> {
    let homepage = homepage.ok_or_else(|| CliError::HomepageMissing(package.to_owned()))?;
    let url = url::Url::parse(homepage).map_err(|error| CliError::InvalidHomepage {
        package: package.to_owned(),
        reason: error.to_string(),
    })?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(CliError::InvalidHomepage {
            package: package.to_owned(),
            reason: "expected an HTTP or HTTPS URL without credentials".to_owned(),
        });
    }
    Ok(url)
}

/// Open the selected package's HTTP(S) homepage in the system browser.
pub(crate) fn home(root: Option<PathBuf>, args: AppArgs) -> Result<(), CliError> {
    let recipe = recipe(root, &args.app)?;
    let package = recipe.manifest.name();
    let url = homepage_url(package, recipe.manifest.manifest().homepage.as_deref())?;
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(url.as_str())
            .spawn()?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = url;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "opening package homepages is only supported on Windows",
        )
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_buckets_have_distinct_colors_and_custom_buckets_share_one() {
        let mut colors: Vec<_> = KNOWN_BUCKETS
            .iter()
            .map(|(name, _)| bucket_color(name))
            .collect();
        colors.sort_unstable();
        colors.dedup();
        assert_eq!(colors.len(), KNOWN_BUCKETS.len());
        assert_eq!(bucket_color("custom-one"), CUSTOM_BUCKET_COLOR);
        assert_eq!(bucket_color("custom-two"), CUSTOM_BUCKET_COLOR);
        assert_eq!(bucket_color("MAIN"), bucket_color("main"));
    }

    #[test]
    fn bucket_labels_use_truecolor_fallback_and_plain_output_modes() {
        let truecolor = bucket_label("main", true, true);
        assert!(truecolor.contains("\x1b[38;2;80;160;255m"));
        assert!(truecolor.ends_with("\x1b[0m"));
        let fallback = bucket_label("main", true, false);
        assert!(fallback.contains("\x1b["));
        assert_eq!(bucket_label("main", false, true), "main");
    }

    #[test]
    fn truecolor_detection_recognizes_advertised_terminal_capabilities() {
        assert!(terminal_supports_truecolor_from(
            Some("truecolor"),
            None,
            false
        ));
        assert!(terminal_supports_truecolor_from(Some("24bit"), None, false));
        assert!(terminal_supports_truecolor_from(
            None,
            Some("xterm-direct"),
            false
        ));
        assert!(terminal_supports_truecolor_from(None, None, true));
        assert!(!terminal_supports_truecolor_from(
            Some(""),
            Some("xterm-256color"),
            false
        ));
    }

    #[test]
    fn homepage_url_accepts_http_and_https_but_rejects_unsafe_targets() {
        assert_eq!(
            homepage_url("app", Some("https://example.test/path"))
                .unwrap()
                .as_str(),
            "https://example.test/path"
        );
        assert_eq!(
            homepage_url("app", Some("http://example.test"))
                .unwrap()
                .scheme(),
            "http"
        );
        assert!(matches!(
            homepage_url("app", None),
            Err(CliError::HomepageMissing(_))
        ));
        for invalid in [
            "javascript:alert(1)",
            "file:///C:/Windows",
            "https://user:pass@example.test",
            "not a URL",
        ] {
            assert!(
                matches!(
                    homepage_url("app", Some(invalid)),
                    Err(CliError::InvalidHomepage { .. })
                ),
                "{invalid}"
            );
        }
    }
}
