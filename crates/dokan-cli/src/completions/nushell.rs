use std::io::{self, Write};

use clap::Command;
use clap_complete::Generator;
use clap_complete_nushell::Nushell;

/// Write Clap's extern declarations with a dynamic completer for supported commands.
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
                    | "export extern \"dokan bucket\" ["
                    | "export extern \"dokan bucket add\" ["
                    | "export extern \"dokan bucket rm\" ["
                    | "export extern \"dokan bucket update\" ["
                    | "export extern \"dokan cache\" ["
                    | "export extern \"dokan cache show\" ["
                    | "export extern \"dokan cache rm\" ["
                    | "export extern \"dokan cat\" ["
                    | "export extern \"dokan cleanup\" ["
                    | "export extern \"dokan config\" ["
                    | "export extern \"dokan config rm\" ["
                    | "export extern \"dokan depends\" ["
                    | "export extern \"dokan download\" ["
                    | "export extern \"dokan hold\" ["
                    | "export extern \"dokan home\" ["
                    | "export extern \"dokan info\" ["
                    | "export extern \"dokan install\" ["
                    | "export extern \"dokan list\" ["
                    | "export extern \"dokan prefix\" ["
                    | "export extern \"dokan reset\" ["
                    | "export extern \"dokan search\" ["
                    | "export extern \"dokan shim\" ["
                    | "export extern \"dokan shim info\" ["
                    | "export extern \"dokan shim list\" ["
                    | "export extern \"dokan shim rm\" ["
                    | "export extern \"dokan shim alter\" ["
                    | "export extern \"dokan unhold\" ["
                    | "export extern \"dokan uninstall\" ["
                    | "export extern \"dokan update\" ["
                    | "export extern \"dokan which\" ["
            ) {
                writeln!(output, "  @complete \"dokan complete\"")?;
            }
            writeln!(output, "{line}")?;
        }
    }
    Ok(())
}
