use std::io::{self, Write};

use dokan_core::{LoadedManifest, ManifestInfo};

use crate::{cli::InspectArgs, error::CliError};

pub(crate) fn run(args: InspectArgs) -> Result<(), CliError> {
    let info = LoadedManifest::from_path(args.manifest)?.info();
    let mut stdout = io::stdout().lock();
    if args.json {
        serde_json::to_writer_pretty(&mut stdout, &info)?;
    } else {
        render_info(&mut stdout, &info)?;
    }
    Ok(())
}

pub(crate) fn render_info(out: &mut impl Write, info: &ManifestInfo) -> io::Result<()> {
    writeln!(out, "{} {}", info.name, info.version)?;
    if let Some(description) = &info.description {
        writeln!(out, "{description}")?;
    }
    if let Some(homepage) = &info.homepage {
        writeln!(out, "Homepage: {homepage}")?;
    }
    if let Some(license) = &info.license {
        writeln!(out, "License: {}", license.identifier)?;
    }
    writeln!(
        out,
        "Dependencies: {}",
        if info.dependencies.is_empty() {
            "none".to_owned()
        } else {
            info.dependencies.join(", ")
        }
    )?;
    for (arch, download) in &info.downloads {
        for url in &download.urls {
            writeln!(out, "Download [{arch}]: {url}")?;
        }
    }
    for (arch, installation) in &info.installation {
        for binary in &installation.binaries {
            writeln!(out, "Binary [{arch}]: {}", binary.path)?;
        }
        for (i, dir) in installation.extract_dir.iter().enumerate() {
            writeln!(out, "Extract directory [{arch}, archive {}]: {dir}", i + 1)?;
        }
        for (i, to) in installation.extract_to.iter().enumerate() {
            writeln!(out, "Extract destination [{arch}, archive {}]: {to}", i + 1)?;
        }
    }
    if !info.script_hooks.is_empty() {
        writeln!(
            out,
            "Script hooks (not executed): {}",
            info.script_hooks.join(", ")
        )?;
    }
    if !info.unknown_fields.is_empty() {
        writeln!(
            out,
            "Unknown fields (not interpreted): {}",
            info.unknown_fields.join(", ")
        )?;
    }
    Ok(())
}
