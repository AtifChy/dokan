use std::{
    ffi::OsStr,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

use console::Style;
use dokan_core::{CatalogLimits, LoadedManifest};

use crate::{
    cli::{AppArgs, InfoArgs},
    commands::{complete, warnings},
    error::CliError,
    inspect::render_info,
    root::store,
};

pub(crate) fn search(
    root: Option<PathBuf>,
    query: Option<String>,
    json: bool,
) -> Result<(), CliError> {
    let cached = store(root)?.search_cached(query.as_deref(), CatalogLimits::default())?;
    warnings(cached.notices)?;
    let report = cached.report;
    let incomplete = !report.errors.is_empty();

    let mut out = io::stdout().lock();

    // Colors follow console's stdout detection, honoring NO_COLOR and CLICOLOR.
    let colors = io::stdout().is_terminal() && console::colors_enabled();

    let output = (|| -> Result<(), CliError> {
        if json {
            let errors: Vec<_> = report.errors.iter().map(ToString::to_string).collect();
            serde_json::to_writer_pretty(
                &mut out,
                &serde_json::json!({"schema_version": 1, "matches": report.matches, "errors": errors}),
            )?;
        } else if report.matches.is_empty() {
            writeln!(out, "No matching packages in registered buckets.")?;
        } else {
            let name_style = Style::new().bold().force_styling(colors);
            let version_style = Style::new().green().force_styling(colors);
            let dim_style = Style::new().dim().force_styling(colors);

            for item in &report.matches {
                let bins = if item.binaries.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", item.binaries.join(", "))
                };

                writeln!(
                    out,
                    "{} {}{}",
                    name_style.apply_to(&item.id),
                    version_style.apply_to(&item.version),
                    dim_style.apply_to(&bins),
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

pub(super) fn recipe(root: Option<PathBuf>, app: &OsStr) -> Result<Recipe, CliError> {
    let path = Path::new(app);
    let text = app.to_str();
    if text.is_some_and(|s| s.contains("://")) {
        return Err(CliError::RemoteManifest);
    }

    let local = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        || path.is_absolute()
        || text.is_some_and(|s| s.starts_with('.') || s.contains('\\'));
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

/// Show recipe metadata with a readable source path and optional literal JSON.
pub(crate) fn info(root: Option<PathBuf>, args: InfoArgs) -> Result<(), CliError> {
    let recipe = recipe(root, &args.app)?;
    let info = recipe.manifest.info();
    let mut out = io::stdout().lock();

    if args.json {
        serde_json::to_writer_pretty(
            &mut out,
            &serde_json::json!({"schema_version": 1, "source": {"bucket": recipe.bucket, "path": recipe.path}, "manifest": info}),
        )?;
        writeln!(out)?;
    } else {
        if let Some(bucket) = &recipe.bucket {
            writeln!(out, "Bucket: {bucket}")?;
        }
        writeln!(
            out,
            "Manifest: {}",
            dunce::simplified(&recipe.path).display()
        )?;

        render_info(&mut out, &info)?;

        if args.verbose {
            serde_json::to_writer_pretty(&mut out, recipe.manifest.document())?;
            writeln!(out)?;
        }
    }

    Ok(())
}

pub(crate) fn cat(root: Option<PathBuf>, args: AppArgs) -> Result<(), CliError> {
    let recipe = recipe(root, &args.app)?;
    let mut out = io::stdout().lock();

    serde_json::to_writer_pretty(&mut out, recipe.manifest.document())?;
    writeln!(out)?;

    Ok(())
}
