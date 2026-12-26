use std::io::{self, Write};

use clap::Command;
use clap_complete::Generator;
use clap_complete_nushell::Nushell;

/// Write Clap's extern declarations with a command-wide package completer.
pub(super) fn write(command: &Command, output: &mut dyn Write) -> io::Result<()> {
    let mut generated = Vec::new();
    Nushell.try_generate(command, &mut generated)?;
    let generated = String::from_utf8(generated).map_err(io::Error::other)?;
    for line in generated.lines() {
        if line.trim() == "module completions {" {
            writeln!(output, "{line}")?;
            output.write_all(include_bytes!("nushell.nu"))?;
        } else {
            if matches!(
                line.trim(),
                "export extern dokan ["
                    | "export extern \"dokan install\" ["
                    | "export extern \"dokan uninstall\" ["
                    | "export extern \"dokan search\" ["
            ) {
                writeln!(output, "  @complete \"dokan complete packages\"")?;
            }
            writeln!(output, "{line}")?;
        }
    }
    Ok(())
}
