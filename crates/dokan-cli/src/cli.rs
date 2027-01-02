use std::{ffi::OsString, path::PathBuf};

use clap::{Args, Parser, Subcommand, ValueEnum, ValueHint};

const PENDING: &str = "This command is not implemented yet.";

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CompletionShell {
    #[value(name = "powershell")]
    PowerShell,
    Nushell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Architecture {
    /// 32-bit x86
    #[value(name = "32bit", aliases = ["32", "x86", "i386", "386", "i686"])]
    X86,
    /// 64-bit x86
    #[value(name = "64bit", aliases = ["64", "x64", "amd64", "x86_64", "x86-64"])]
    X64,
    /// 64-bit ARM
    #[value(name = "arm64", aliases = ["arm", "aarch64"])]
    Arm64,
}

impl From<Architecture> for dokan_core::Architecture {
    fn from(value: Architecture) -> Self {
        match value {
            Architecture::X86 => Self::X86,
            Architecture::X64 => Self::X64,
            Architecture::Arm64 => Self::Arm64,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "dokan",
    bin_name = "dokan",
    version,
    about = "A native package manager for Windows",
    disable_version_flag = true
)]
pub(crate) struct Cli {
    /// dokan root (overrides DOKAN_ROOT. Default: %LOCALAPPDATA%\dokan)
    #[arg(long, global = true, hide = true, value_name = "PATH", value_hint = ValueHint::DirPath)]
    pub root: Option<PathBuf>,
    /// PowerShell executable for package scripts (default: pwsh.exe, then powershell.exe on PATH)
    #[arg(long, global = true, hide = true, value_name = "PATH", value_hint = ValueHint::ExecutablePath)]
    pub powershell: Option<PathBuf>,
    /// Print dokan's version
    #[arg(short, long, action = clap::ArgAction::Version)]
    version: Option<bool>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Manage aliases (pending).
    #[command(after_help = PENDING)]
    Alias(AliasArgs),
    /// Manage buckets.
    Bucket(BucketArgs),
    /// Show or clear cached downloads.
    #[command(after_help = concat!(
        "Use `cache show` to list checked and unverified downloads.\n",
        "Use `cache rm APP...` to remove selected entries or `cache rm --all`\n",
        "to clear the cache. Use '*' alone to show or remove all entries.\n\n",
        "Checked artifacts are reused by digest. Unverified downloads are retained\n",
        "for inspection but are always fetched again."
    ))]
    Cache(CacheArgs),
    /// Show or remove inactive package versions.
    #[command(
        override_usage = "dokan cleanup [APP]... [OPTIONS]",
        after_help = concat!(
            "Run without arguments to list inactive versions, outdated cached downloads,\n",
            "and quarantined search cache files without changing anything. Use APP...,\n",
            "'*', or --all to remove inactive versions. --cache also removes outdated\n",
            "downloads. Use --global for global installs (mutation requires an elevated\n",
            "terminal). Close running apps and use 'dokan cleanup APP' to retry pending\n",
            "cleanup for one app."
        )
    )]
    Cleanup(CleanupArgs),
    /// Show an app's manifest.
    Cat(AppArgs),
    /// Check for potential problems.
    #[command(after_help = concat!(
        "Runs read-only local checks for Windows prerequisites, root layout,\n",
        "buckets, recovery journals, deferred cleanup and package integrity without\n",
        "creating storage or using the network."
    ))]
    Checkup(CheckupArgs),
    /// Print a shell completion script.
    Completions {
        #[arg(value_enum)]
        shell: CompletionShell,
    },
    /// Read, set, or remove configuration values.
    #[command(after_help = concat!(
        "Use header_gap (true or false) to space progress headings.\n",
        "Use use_dokan_path (true or false) to manage PATH entries via DOKAN_PATH."
    ))]
    Config(ConfigArgs),
    /// Create a package manifest from a URL.
    Create { url: String },
    /// List dependencies in installation order.
    Depends(DependsArgs),
    /// Download package artifacts into the cache without installing them.
    #[command(after_help = concat!(
        "Accepts local manifest paths, registered bucket packages, APP@VERSION\n",
        "from registered Git history (deepening shallow HTTPS buckets within\n",
        "10,000 commits), or HTTP(S) manifest URLs. Remote manifests follow at\n",
        "most five validated HTTP(S) redirects.\n\n",
        "Use --force to fetch again and --skip-hash-check only when you\n",
        "understand the risk. Dokan does not automatically update itself, so\n",
        "--no-update-scoop is accepted for Scoop compatibility."
    ))]
    Download(DownloadArgs),
    /// Export installed packages and buckets in Scoopfile format.
    #[command(after_help = "Writes JSON to stdout.")]
    Export(ExportArgs),
    /// Hold installed packages to disable updates.
    #[command(
        after_help = "Use --global to select global installs (requires an elevated terminal)."
    )]
    Hold(HoldArgs),
    /// Open a package's homepage.
    Home(AppArgs),
    /// Import supported settings, buckets and apps from a Scoopfile.
    #[command(
        after_help = "Use a local path or HTTP(S) URL.\nOnly import trusted Scoopfiles. Apps may run scripts."
    )]
    Import { scoopfile: OsString },
    /// Show app information.
    #[command(after_help = concat!(
        "Reads local recipes only. Use bucket/name to select a source.\n",
        "-v shows full paths, cached sizes and architecture details without\n",
        "network access. --json emits versioned metadata."
    ))]
    Info(InfoArgs),
    /// Install apps.
    #[command(after_help = concat!(
        "Accepts local JSON files, registered bucket packages, or APP@VERSION\n",
        "and BUCKET/APP@VERSION from registered Git bucket history (including\n",
        "replacing another installed version). Installs explicit dependencies\n",
        "before their dependents unless --independent is given, and reuses\n",
        "matching installed dependencies.\n\n",
        "Supports native archive extraction, installer and uninstaller files,\n",
        "PowerShell hooks, native and script shims, external command references,\n",
        "persistence, user environment values and PATH entries, Start Menu\n",
        "shortcuts, PowerShell modules, cookies and notes.\n\n",
        "Use --powershell PATH to select the script engine. Required unsupported\n",
        "features are rejected before download."
    ))]
    Install(InstallArgs),
    /// List installed apps.
    List { query: Option<String> },
    /// Show an app's install path.
    Prefix(AppArgs),
    /// Restore package integrations.
    #[command(after_help = concat!(
        "Reapply owned commands and native integrations from the active\n",
        "generation, or select a retained version with APP@VERSION.\n",
        "Use '*' or --all to reset every app. Recipe hooks are not run."
    ))]
    Reset(ResetArgs),
    /// Search available apps.
    Search {
        query: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Manage command shims.
    #[command(after_help = concat!(
        "List and inspect installed aliases. Add/remove custom EXE, COM, BAT,\n",
        "CMD and PowerShell aliases with owned files. Use --global to inspect\n",
        "or manage global shims."
    ))]
    Shim(ShimArgs),
    /// Show installed app and bucket status.
    #[command(after_help = concat!(
        "Checks installed app versions and whether managed buckets have upstream\n",
        "changes. Use --local to skip remote checks."
    ))]
    Status(StatusArgs),
    /// Remove installed package update holds.
    #[command(
        after_help = "Use --global to select global installs (requires an elevated terminal)."
    )]
    Unhold(HoldArgs),
    /// Uninstall apps.
    Uninstall(UninstallArgs),
    /// Update apps or buckets.
    #[command(after_help = concat!(
        "Without apps, checks installed apps for available updates. Use --all to\n",
        "install all available updates. Use --force to bypass the bucket resync\n",
        "rest period."
    ))]
    Update(UpdateArgs),
    /// Update Dokan itself.
    #[command(after_help = concat!(
        "Updates the running copy installed by install.ps1. Stable releases are\n",
        "selected by default. Dokan never downgrades."
    ))]
    SelfUpdate(SelfUpdateArgs),
    /// Check package hashes or URLs with VirusTotal (pending).
    #[command(after_help = PENDING)]
    Virustotal(VirustotalArgs),
    /// Locate a command or shim.
    Which { command: OsString },
}

#[derive(Debug, Args)]
pub(crate) struct AppArgs {
    pub app: OsString,
}

#[derive(Debug, Args)]
pub(crate) struct AliasArgs {
    #[command(subcommand)]
    pub action: AliasAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum AliasAction {
    Add {
        name: String,
        command: OsString,
        description: Option<String>,
    },
    Rm {
        name: String,
    },
    List {
        #[arg(short, long)]
        verbose: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct BucketArgs {
    #[command(subcommand)]
    pub action: BucketAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum BucketAction {
    /// Clone a bucket or register an existing directory.
    Add {
        name: String,
        #[arg(required_if_eq("local", "true"))]
        repo: Option<PathBuf>,
        #[arg(long)]
        local: bool,
    },
    List,
    Known,
    Rm {
        name: String,
    },
    Update {
        name: Option<String>,
        /// Refresh buckets even if synced within the rest period.
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct CacheArgs {
    #[command(subcommand)]
    pub action: Option<CacheAction>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum CacheAction {
    /// List cached downloads, optionally filtered by app.
    Show { apps: Vec<OsString> },
    /// Remove cached downloads for one or more apps, or all entries.
    Rm {
        #[arg(
            value_name = "APP",
            required_unless_present = "all",
            conflicts_with = "all"
        )]
        apps: Vec<OsString>,
        #[arg(short, long)]
        all: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct CheckupArgs {
    /// Show passing checks in addition to warnings and errors.
    #[arg(short, long, conflicts_with = "json")]
    pub verbose: bool,
    /// Emit check results as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct CleanupArgs {
    #[arg(conflicts_with = "all", value_name = "APP")]
    pub apps: Vec<OsString>,
    #[arg(short = 'a', long)]
    pub all: bool,
    #[arg(short = 'g', long)]
    pub global: bool,
    /// Also remove outdated downloads.
    #[arg(short = 'k', long)]
    pub cache: bool,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct ConfigArgs {
    #[arg(value_name = "NAME")]
    pub name: Option<String>,
    #[arg(value_name = "VALUE", requires = "name")]
    pub value: Option<String>,
    /// Print configuration as JSON.
    #[arg(long, conflicts_with_all = ["path", "value"])]
    pub json: bool,
    /// Show the built-in defaults.
    #[arg(long, conflicts_with_all = ["effective", "path", "value"])]
    pub default: bool,
    /// Show the resolved configuration.
    #[arg(long, conflicts_with_all = ["default", "path", "value"])]
    pub effective: bool,
    /// Print the configuration file path.
    #[arg(long, conflicts_with_all = ["json", "default", "effective", "name", "value"])]
    pub path: bool,
    #[command(subcommand)]
    pub action: Option<ConfigAction>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ConfigAction {
    /// Remove a stored setting.
    Rm {
        #[arg(value_name = "NAME")]
        name: String,
    },
}

#[derive(Debug, Args)]
pub(crate) struct DependsArgs {
    pub app: OsString,
    /// Architecture for Scoop CLI compatibility. Dependency lists are currently architecture-independent.
    #[arg(short, long, value_enum, ignore_case = true)]
    pub arch: Option<Architecture>,
}

#[derive(Debug, Args)]
pub(crate) struct DownloadArgs {
    #[arg(required = true, value_name = "APP")]
    pub apps: Vec<OsString>,
    /// Fetch artifacts again instead of using checked cache entries.
    #[arg(short, long)]
    pub force: bool,
    /// Skip hash verification. Unverified downloads are retained separately and never reused.
    #[arg(short, long)]
    pub skip_hash_check: bool,
    /// Accepted for Scoop compatibility. Dokan does not automatically update itself.
    #[arg(short = 'n', long, short_alias = 'u')]
    pub no_update_scoop: bool,
    /// Select the manifest architecture.
    #[arg(short, long, value_enum, ignore_case = true)]
    pub arch: Option<Architecture>,
}

#[derive(Debug, Args)]
pub(crate) struct ExportArgs {
    /// Include saved configuration settings.
    #[arg(short, long)]
    pub config: bool,
}

#[derive(Debug, Args)]
pub(crate) struct HoldArgs {
    #[arg(required = true, value_name = "APP")]
    pub apps: Vec<OsString>,
    #[arg(short, long)]
    pub global: bool,
}

#[derive(Debug, Args)]
pub(crate) struct InfoArgs {
    pub app: OsString,
    /// Show full paths, cached sizes, and architecture details.
    #[arg(short, long, conflicts_with = "json")]
    pub verbose: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct InstallArgs {
    #[arg(required = true, value_name = "APP")]
    pub apps: Vec<OsString>,
    /// Install globally.
    #[arg(short, long)]
    pub global: bool,
    /// Skip automatic dependency installation.
    #[arg(short, long)]
    pub independent: bool,
    /// Do not use the download cache.
    #[arg(short = 'k', long)]
    pub no_cache: bool,
    /// Skip artifact hash validation.
    #[arg(short, long)]
    pub skip_hash_check: bool,
    /// Suppress automatic pre-operation self-update (legacy Scoop spelling).
    #[arg(short = 'u', long)]
    pub no_update_scoop: bool,
    /// Requested architecture (Scoop aliases accepted, case-insensitively).
    #[arg(short, long, value_enum, ignore_case = true)]
    pub arch: Option<Architecture>,
    /// Show per-package download rows and successful hook timings.
    #[arg(long)]
    pub verbose: bool,
}

#[derive(Debug, Args)]
pub(crate) struct ResetArgs {
    #[arg(
        required_unless_present = "all",
        conflicts_with = "all",
        value_name = "APP[@VERSION]"
    )]
    pub apps: Vec<OsString>,
    #[arg(short = 'a', long)]
    pub all: bool,
}

#[derive(Debug, Args)]
pub(crate) struct ShimArgs {
    #[arg(short, long, global = true)]
    pub global: bool,
    #[command(subcommand)]
    pub action: ShimAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ShimAction {
    Add {
        name: String,
        command_path: OsString,
        args: Vec<OsString>,
    },
    Rm {
        #[arg(required = true)]
        names: Vec<String>,
    },
    List {
        patterns: Vec<String>,
    },
    Info {
        name: String,
        /// Show fixed arguments and the recorded launcher fingerprint.
        #[arg(short, long)]
        verbose: bool,
    },
    /// Choose which installed app provides a command.
    Alter {
        name: String,
        /// Select the app without prompting.
        #[arg(long, value_name = "APP")]
        provider: Option<String>,
    },
}

#[derive(Debug, Args)]
pub(crate) struct StatusArgs {
    /// Skip remote checks and use local manifests and bucket state only.
    #[arg(short, long)]
    pub local: bool,
}

#[derive(Debug, Args)]
pub(crate) struct UninstallArgs {
    #[arg(required = true, value_name = "APP")]
    pub apps: Vec<OsString>,
    /// Uninstall globally.
    #[arg(short, long)]
    pub global: bool,
    /// Also remove persistent application data.
    #[arg(short, long)]
    pub purge: bool,
}

#[derive(Debug, Args)]
pub(crate) struct UpdateArgs {
    /// Apps to update.
    #[arg(value_name = "APP")]
    pub apps: Vec<OsString>,
    #[arg(short, long)]
    pub global: bool,
    /// Reinstall equal versions and bypass the bucket resync rest period. Downgrades are not supported.
    #[arg(short, long)]
    pub force: bool,
    /// Skip automatic dependency installation and updates.
    #[arg(short, long)]
    pub independent: bool,
    #[arg(short = 'k', long)]
    pub no_cache: bool,
    #[arg(short, long)]
    pub skip_hash_check: bool,
    /// Hide progress and routine messages.
    #[arg(short, long)]
    pub quiet: bool,
    /// Show per-package download rows and successful hook timings.
    #[arg(long, conflicts_with = "quiet")]
    pub verbose: bool,
    /// Update all installed apps and their dependencies.
    #[arg(short, long, conflicts_with = "apps")]
    pub all: bool,
}

#[derive(Debug, Args)]
pub(crate) struct SelfUpdateArgs {
    /// Check for an update without installing it.
    #[arg(long, conflicts_with = "force")]
    pub check: bool,
    /// Reinstall even if the selected release is already installed.
    #[arg(long, conflicts_with = "check")]
    pub force: bool,
    /// Include prereleases when checking for an update.
    #[arg(long)]
    pub prerelease: bool,
    /// Recover an interrupted update or remove verified backups offline.
    #[arg(long, conflicts_with_all = ["check", "force", "prerelease"])]
    pub recover: bool,
}

#[derive(Debug, Args)]
pub(crate) struct VirustotalArgs {
    #[arg(value_name = "APP")]
    pub apps: Vec<OsString>,
    #[arg(short, long)]
    pub all: bool,
    #[arg(short, long)]
    pub scan: bool,
    #[arg(short, long)]
    pub no_depends: bool,
    #[arg(short = 'u', long)]
    pub no_update_scoop: bool,
    #[arg(short, long)]
    pub passthru: bool,
}

#[cfg(test)]
#[path = "scoop_contract.rs"]
mod scoop_contract;

#[cfg(test)]
mod tests {
    use super::*;

    /// Accept engine selection on either side of each package lifecycle subcommand.
    #[test]
    fn powershell_selection_is_global_for_package_lifecycles() {
        for command in ["install", "update", "uninstall"] {
            for args in [
                ["dokan", "--powershell", "C:/tools/pwsh.exe", command, "app"],
                ["dokan", command, "app", "--powershell", "C:/tools/pwsh.exe"],
            ] {
                let cli = Cli::try_parse_from(args).unwrap();
                assert_eq!(cli.powershell, Some(PathBuf::from("C:/tools/pwsh.exe")));
            }
        }
    }

    /// Expose a long-only verbose flag on install and update, conflicting with quiet on update.
    #[test]
    fn install_and_update_accept_long_verbose_flag() {
        let cli = Cli::try_parse_from(["dokan", "install", "app"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Install(InstallArgs { verbose: false, .. }))
        ));
        let cli = Cli::try_parse_from(["dokan", "install", "app", "--verbose"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Install(InstallArgs { verbose: true, .. }))
        ));
        let cli = Cli::try_parse_from(["dokan", "update", "--all"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Update(UpdateArgs { verbose: false, .. }))
        ));
        for args in [
            vec!["dokan", "update", "--all", "--verbose"],
            vec!["dokan", "update", "app", "--verbose"],
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(matches!(
                cli.command,
                Some(Command::Update(UpdateArgs { verbose: true, .. }))
            ));
        }
        assert!(Cli::try_parse_from(["dokan", "update", "--all", "--quiet", "--verbose"]).is_err());

        let mut cmd = <Cli as clap::CommandFactory>::command();
        for name in ["install", "update"] {
            let help = cmd
                .find_subcommand_mut(name)
                .unwrap()
                .render_help()
                .to_string();
            assert!(help.contains("--verbose"), "{name}: {help}");
            assert!(!help.contains("-v, --verbose"), "{name}: {help}");
        }
    }

    #[test]
    fn self_update_options_are_parsed_and_exclusive() {
        for (args, check, force, prerelease) in [
            (vec!["dokan", "self-update"], false, false, false),
            (vec!["dokan", "self-update", "--check"], true, false, false),
            (vec!["dokan", "self-update", "--force"], false, true, false),
            (
                vec!["dokan", "self-update", "--prerelease"],
                false,
                false,
                true,
            ),
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(matches!(
                cli.command,
                Some(Command::SelfUpdate(SelfUpdateArgs {
                    check: parsed_check,
                    force: parsed_force,
                    prerelease: parsed_prerelease,
                    recover: false,
                })) if parsed_check == check && parsed_force == force && parsed_prerelease == prerelease
            ));
        }
        assert!(Cli::try_parse_from(["dokan", "self-update", "--check", "--force"]).is_err());

        let mut command = <Cli as clap::CommandFactory>::command();
        let help = command
            .find_subcommand_mut("self-update")
            .unwrap()
            .render_help()
            .to_string();
        for option in ["--check", "--force", "--prerelease", "--recover"] {
            assert!(help.contains(option), "{help}");
        }
    }

    /// Keep subcommand extended help wrapped within 80 columns.
    #[test]
    fn subcommand_after_help_lines_stay_within_80_columns() {
        let command = <Cli as clap::CommandFactory>::command();
        for subcommand in command.get_subcommands() {
            if let Some(after_help) = subcommand.get_after_help() {
                let text = after_help.to_string();
                for line in text.lines() {
                    assert!(
                        line.chars().count() <= 80,
                        "{}: line exceeds 80 chars ({}): {line:?}",
                        subcommand.get_name(),
                        line.chars().count()
                    );
                }
            }
        }
    }
}
