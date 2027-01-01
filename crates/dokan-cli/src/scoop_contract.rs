//! Everyday parser forms from ScoopInstaller/Scoop@f23697ec060ddb91c72a3749aaff224fd86b84c6
//! (`libexec/scoop-*.ps1` and `lib/core.ps1` Format-ArchitectureString).
//! Runtime coverage lives in the CLI integration tests. Excludes alias, VirusTotal,
//! shim update. Dokan accepts interactive shim alter and explicit --provider selection.

use clap::Parser;

use super::{Architecture, Cli, Command};

/// Each space separates literal arguments in these fixtures. No shell is involved.
#[test]
fn everyday_commands_and_flags_parse() {
    for form in [
        "install git",
        "install git -g -i -k -s -u",
        "install git --global --independent --no-cache --skip-hash-check --no-update-scoop",
        "uninstall git -g -p",
        "uninstall git --global --purge",
        "update",
        "update *",
        "update -g -f -i -k -s -q -a",
        "update --global --force --independent --no-cache --skip-hash-check --quiet --all",
        "download git -f -s -u",
        "download git --force --skip-hash-check --no-update-scoop",
        "list ^git$",
        "search git",
        "info git -v",
        "info git --verbose",
        "cat git",
        "prefix git",
        "home git",
        "status",
        "status -l",
        "status --local",
        "checkup",
        "which git",
        "bucket list",
        "bucket known",
        "bucket add extras",
        "bucket add extras https://example.invalid/extras",
        "bucket rm extras",
        "cache show *",
        "cache rm git ripgrep",
        "config",
        "config bucket_update_interval 30",
        "config rm bucket_update_interval",
        "export -c",
        "export --config",
        "import Scoopfile.json",
        "hold git -g",
        "hold git --global",
        "unhold git -g",
        "unhold git --global",
        "cleanup -a -g -k",
        "cleanup --all --global --cache",
        "reset -a",
        "reset --all",
        "shim list -g",
        "shim add git C:/tools/git.exe",
        "shim rm git",
        "shim info git -v",
        "shim info git --verbose --global",
        "shim alter git",
        "shim alter git --provider git",
    ] {
        Cli::try_parse_from(std::iter::once("dokan").chain(form.split_ascii_whitespace()))
            .unwrap_or_else(|error| panic!("{form}: {error}"));
    }
}

/// Verify the selected architecture, including aliases that differ only by case.
#[test]
fn architectures_resolve_consistently() {
    for (expected, aliases) in [
        (Architecture::X86, "32bit 32 x86 i386 386 i686"),
        (Architecture::X64, "64bit 64 x64 amd64 x86_64 x86-64"),
        (Architecture::Arm64, "arm64 arm aarch64"),
    ] {
        for alias in aliases.split_ascii_whitespace() {
            for command in ["install", "download", "depends"] {
                for (flag, value) in [
                    ("-a", alias.to_owned()),
                    ("--arch", alias.to_ascii_uppercase()),
                ] {
                    let cli = Cli::try_parse_from(["dokan", command, "git", flag, &value]).unwrap();
                    let actual = match cli.command.unwrap() {
                        Command::Install(args) => args.arch,
                        Command::Download(args) => args.arch,
                        Command::Depends(args) => args.arch,
                        _ => unreachable!(),
                    };
                    assert_eq!(actual, Some(expected), "{command} {flag} {value}");
                }
            }
        }
    }
}
