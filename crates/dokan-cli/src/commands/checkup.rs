use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

use console::Style;
use dokan_core::{CheckupInput, CheckupSeverity, SHIM_LAUNCHER_FILE, run_checkup};

use crate::{cli::CheckupArgs, error::CliError};

/// Run read-only environment and storage health checks and render text or JSON output.
pub(crate) fn checkup(
    root: Option<PathBuf>,
    args: CheckupArgs,
    powershell: Option<PathBuf>,
) -> Result<(), CliError> {
    let user_root = crate::root::path(root)?;
    let global_root = crate::root::global_path().ok();
    let shim_launcher = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(SHIM_LAUNCHER_FILE)));
    let search_path = std::env::var_os("PATH");
    #[cfg(windows)]
    let (user_environment, machine_environment) = (
        Some(dokan_core::EnvironmentTarget::current_user()),
        Some(dokan_core::EnvironmentTarget::machine()),
    );
    #[cfg(not(windows))]
    let (user_environment, machine_environment) = (None, None);

    let report = run_checkup(&CheckupInput {
        user_root,
        global_root,
        shim_launcher,
        powershell,
        search_path,
        user_environment,
        machine_environment,
    });

    let mut out = io::stdout().lock();
    if args.json {
        serde_json::to_writer_pretty(
            &mut out,
            &serde_json::json!({
                "schema_version": 1,
                "checks": report.items,
                "deferred_cleanup": report.deferred_cleanup,
                "warnings": report.warning_count(),
                "errors": report.error_count(),
            }),
        )?;
        writeln!(out)?;
    } else {
        let colors = io::stdout().is_terminal() && console::colors_enabled();
        let ok_style = Style::new().green().force_styling(colors);
        let warn_style = Style::new().yellow().force_styling(colors);
        let err_style = Style::new().red().force_styling(colors);
        let dim_style = Style::new().dim().force_styling(colors);

        let visible: Vec<_> = report
            .items
            .iter()
            .filter(|item| args.verbose || item.severity != CheckupSeverity::Ok)
            .collect();

        if visible.is_empty() {
            writeln!(out, "No problems identified!")?;
        } else {
            for item in visible {
                let label = match item.severity {
                    CheckupSeverity::Ok => ok_style.apply_to("OK   "),
                    CheckupSeverity::Warning => warn_style.apply_to("WARN "),
                    CheckupSeverity::Error => err_style.apply_to("ERROR"),
                };
                writeln!(out, "{label} {}: {}", item.title, item.message)?;
                if item.id == "state.deferred" && !report.deferred_cleanup.is_empty() {
                    let rows = report.deferred_cleanup.iter().map(|entry| {
                        [
                            entry.name.clone(),
                            if entry.global { "Global" } else { "User" }.to_owned(),
                            format!("{}/{}", entry.generations, entry.generation_limit),
                            format!("{}/{}", entry.workspaces, entry.workspace_limit),
                            super::cleanup::deferred_info(entry, false),
                        ]
                    });
                    crate::table::write_rows(
                        &mut out,
                        ["Name", "Scope", "Generations", "Workspaces", "Info"],
                        rows,
                        crate::table::stdout_output(),
                    )?;
                }
                if let Some(remediation) = &item.remediation {
                    writeln!(out, "      {}", dim_style.apply_to(remediation))?;
                }
            }
            if report.is_clean() {
                writeln!(out, "No problems identified!")?;
            } else {
                writeln!(
                    out,
                    "{}",
                    summary_line(report.warning_count(), report.error_count())
                )?;
            }
        }
    }

    if report.has_errors() {
        Err(CliError::Partial {
            count: report.error_count(),
        })
    } else {
        Ok(())
    }
}

/// Format a singular/plural summary for checkup warnings and errors.
fn summary_line(warnings: usize, errors: usize) -> String {
    let warn_part = (warnings > 0)
        .then(|| format!("{warnings} warning{}", if warnings == 1 { "" } else { "s" }));
    let err_part =
        (errors > 0).then(|| format!("{errors} error{}", if errors == 1 { "" } else { "s" }));
    match (warn_part, err_part) {
        (Some(w), Some(e)) => format!("Found {w} and {e}"),
        (Some(w), None) => format!("Found {w}"),
        (None, Some(e)) => format!("Found {e}"),
        (None, None) => "No problems identified!".to_owned(),
    }
}
