use std::{
    io::{self, Write},
    path::PathBuf,
};

use dokan_core::config::{Config, ConfigStore};

use crate::{
    cli::{ConfigAction, ConfigArgs},
    error::CliError,
};

/// Read and update the selected root's explicit configuration values.
pub(crate) fn config(root: Option<PathBuf>, args: ConfigArgs) -> Result<(), CliError> {
    let root = crate::root::path(root)?;
    let store = ConfigStore::new(root);
    if args.path {
        writeln!(io::stdout().lock(), "{}", store.path().display())?;
        return Ok(());
    }
    if let Some(ConfigAction::Rm { name }) = &args.action {
        store.remove(name)?;
        writeln!(io::stdout().lock(), "Removed {name}")?;
        return Ok(());
    }

    if let (Some(name), Some(value)) = (&args.name, &args.value) {
        store.set(name, value)?;
        writeln!(io::stdout().lock(), "Set {name} to {value}")?;
        return Ok(());
    }

    let values = if args.default {
        serde_json::to_value(Config::default().resolve())?
    } else {
        let config = store.load()?;
        if args.effective {
            serde_json::to_value(config.resolve())?
        } else {
            serde_json::to_value(config)?
        }
    };
    if let Some(name) = &args.name {
        Config::default().get(name)?;
        let value = &values[name];
        if value.is_null() && !args.json {
            return Err(CliError::ConfigSettingNotSet(name.clone()));
        }
        writeln!(io::stdout().lock(), "{value}")?;
        return Ok(());
    }
    write_json_or_text(args.json, values)
}

/// Render the same allowlisted settings for scripts and human readers.
fn write_json_or_text(json: bool, values: serde_json::Value) -> Result<(), CliError> {
    let mut stdout = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut stdout, &values)?;
        writeln!(stdout)?;
    } else if let Some(values) = values.as_object() {
        for (name, value) in values {
            writeln!(stdout, "{name}: {value}")?;
        }
    }
    Ok(())
}
