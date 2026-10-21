use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Error;

pub type Extensions = BTreeMap<String, Value>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StringList {
    One(String),
    Many(Vec<String>),
}

impl StringList {
    pub fn as_slice(&self) -> &[String] {
        match self {
            Self::One(value) => std::slice::from_ref(value),
            Self::Many(value) => value.as_slice(),
        }
    }

    pub(super) fn validate(&self, field: &str) -> Result<(), Error> {
        let values = self.as_slice();
        if values.is_empty() || values.iter().any(|s| s.trim().is_empty()) {
            return Err(Error::EmptyStrings {
                field: field.to_owned(),
            });
        }
        Ok(())
    }

    pub(super) fn validate_script(&self, field: &str) -> Result<(), Error> {
        if matches!(self, Self::Many(lines) if lines.is_empty()) {
            return invalid(
                field,
                "script arrays must contain at least one non-empty string",
            );
        }
        Ok(())
    }
}

pub(super) fn strings(value: Option<&StringList>) -> Vec<String> {
    value.map_or_else(Vec::new, |v| v.as_slice().to_vec())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum License {
    Identifier(String),
    Details(LicenseDetails),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LicenseDetails {
    pub identifier: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(flatten)]
    pub extensions: Extensions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LicenseInfo {
    pub identifier: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl License {
    pub fn info(&self) -> LicenseInfo {
        match self {
            Self::Identifier(identifier) => LicenseInfo {
                identifier: identifier.clone(),
                url: None,
            },
            Self::Details(details) => LicenseInfo {
                identifier: details.identifier.clone(),
                url: details.url.clone(),
            },
        }
    }

    pub fn validate(&self, prefix: &str) -> Result<(), Error> {
        let identifier = match self {
            Self::Identifier(value) => value,
            Self::Details(value) => &value.identifier,
        };
        nonempty(identifier, prefix)
    }

    pub(super) fn collect_unknown(&self, prefix: &str, fields: &mut Vec<String>) {
        if let Self::Details(value) = self {
            collect_extensions(&value.extensions, prefix, fields);
        }
    }
}

/// Scoop's scalar or list form for bin/persist.
/// Nested entries keep positional meaning: bin=[path, alias, arguments], persist=[source, target].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Entries {
    One(String),
    Many(Vec<Entry>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Entry {
    Path(String),
    Named(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BinaryInfo {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersistInfo {
    pub source: String,
    pub target: String,
}

impl Entries {
    fn entries(&self) -> impl Iterator<Item = &[String]> {
        let (single, many) = match self {
            Self::One(value) => (Some(std::slice::from_ref(value)), None),
            Self::Many(value) => (None, Some(value)),
        };
        single
            .into_iter()
            .chain(many.into_iter().flatten().map(|entry| match entry {
                Entry::Path(path) => std::slice::from_ref(path),
                Entry::Named(list) => list.as_slice(),
            }))
    }

    pub(super) fn validate(&self, prefix: &str, maximum: usize) -> Result<(), Error> {
        if matches!(self, Self::Many(entries) if entries.is_empty()) {
            return invalid(prefix, "must contain at least one entry");
        }
        for (index, values) in self.entries().enumerate() {
            let field = &format!("{prefix}[{index}]");
            if values.is_empty() || values.len() > maximum {
                return invalid(field, "entry has an unsupported number of elements");
            }
            for value in values.iter().take(2) {
                nonempty(value, field)?;
            }
        }
        Ok(())
    }

    pub(super) fn binaries(&self) -> Vec<BinaryInfo> {
        self.entries()
            .map(|values| BinaryInfo {
                path: values[0].clone(),
                alias: values.get(1).cloned(),
                arguments: values.get(2).cloned(),
            })
            .collect()
    }

    pub(super) fn persists(&self) -> Vec<PersistInfo> {
        self.entries()
            .map(|values| PersistInfo {
                source: values[0].clone(),
                target: values.get(1).unwrap_or(&values[0]).clone(),
            })
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<StringList>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<StringList>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep: Option<bool>,
    #[serde(rename = "_comment")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(flatten)]
    pub extensions: Extensions,
}

impl Installer {
    pub(super) fn validate(&self, prefix: &str) -> Result<(), Error> {
        if let Some(file) = &self.file {
            nonempty(file, &format!("{prefix}file"))?;
        }
        if let Some(script) = &self.script {
            script.validate_script(&format!("{prefix}script"))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Shortcuts(pub Vec<Vec<String>>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShortcutInfo {
    pub target: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

impl Shortcuts {
    pub(super) fn validate(&self, prefix: &str) -> Result<(), Error> {
        if self.0.is_empty() {
            return invalid(prefix, "must contain at least one shortcut");
        }
        for (index, values) in self.0.iter().enumerate() {
            let field = format!("{prefix}[{index}]");
            if !(2..=4).contains(&values.len()) {
                return invalid(
                    &field,
                    "shortcut requires 2 to 4 elements: target, name, optional arguments, optional icon",
                );
            }
            nonempty(&values[0], &field)?;
            nonempty(&values[1], &field)?;
        }
        Ok(())
    }

    pub(super) fn info(&self) -> Vec<ShortcutInfo> {
        self.0
            .iter()
            .map(|values| ShortcutInfo {
                target: values[0].clone(),
                name: values[1].clone(),
                arguments: values.get(2).cloned(),
                icon: values.get(3).cloned(),
            })
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerShellModule {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(flatten)]
    pub extensions: Extensions,
}

pub(super) fn collect_extensions(value: &Extensions, prefix: &str, fields: &mut Vec<String>) {
    fields.extend(value.keys().map(|key| format!("{prefix}{key}")));
}

pub(super) fn nonempty(value: &str, field: &str) -> Result<(), Error> {
    if value.trim().is_empty() {
        return invalid(field, "must not be empty");
    }
    Ok(())
}

pub(super) fn invalid<T>(field: &str, reason: &'static str) -> Result<T, Error> {
    Err(Error::InvalidField {
        field: field.to_owned(),
        reason,
    })
}
