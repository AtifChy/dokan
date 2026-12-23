use std::collections::BTreeMap;

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, MapAccess, Visitor},
    ser::SerializeMap,
};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseDetails {
    pub identifier: String,
    pub url: Option<String>,
    pub extensions: Extensions,
}

impl Serialize for LicenseDetails {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("identifier", &self.identifier)?;
        serialize_opt(&mut map, "url", &self.url)?;
        serialize_extensions(&mut map, &self.extensions)?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for LicenseDetails {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LicenseDetailsVisitor;
        impl<'de> Visitor<'de> for LicenseDetailsVisitor {
            type Value = LicenseDetails;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("struct LicenseDetails")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut identifier = None;
                let mut url = None;
                let mut extensions = Extensions::new();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "identifier" => set_once(&mut identifier, "identifier", &mut map)?,
                        "url" => set_opt_once(&mut url, "url", &mut map)?,
                        _ => {
                            extensions.insert(key, map.next_value()?);
                        }
                    }
                }
                Ok(LicenseDetails {
                    identifier: identifier.ok_or_else(|| de::Error::missing_field("identifier"))?,
                    url: url.flatten(),
                    extensions,
                })
            }
        }
        deserializer.deserialize_map(LicenseDetailsVisitor)
    }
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
    /// Borrow each outer entry without flattening its tuple.
    pub(crate) fn entries(&self) -> impl Iterator<Item = &[String]> {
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

    /// Normalize scalar and tuple bin entries while retaining aliases and argument text.
    pub(crate) fn binaries(&self) -> Vec<BinaryInfo> {
        self.entries()
            .map(|values| BinaryInfo {
                path: values[0].clone(),
                alias: values.get(1).cloned(),
                arguments: values.get(2).cloned(),
            })
            .collect()
    }

    pub(crate) fn persists(&self) -> Vec<PersistInfo> {
        self.entries()
            .map(|values| PersistInfo {
                source: values[0].clone(),
                target: values.get(1).unwrap_or(&values[0]).clone(),
            })
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Installer {
    pub file: Option<String>,
    pub args: Option<StringList>,
    pub script: Option<StringList>,
    pub keep: Option<bool>,
    pub comment: Option<String>,
    pub extensions: Extensions,
}

impl Serialize for Installer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        serialize_opt(&mut map, "file", &self.file)?;
        serialize_opt(&mut map, "args", &self.args)?;
        serialize_opt(&mut map, "script", &self.script)?;
        serialize_opt(&mut map, "keep", &self.keep)?;
        serialize_opt(&mut map, "_comment", &self.comment)?;
        serialize_extensions(&mut map, &self.extensions)?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for Installer {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct InstallerVisitor;
        impl<'de> Visitor<'de> for InstallerVisitor {
            type Value = Installer;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("struct Installer")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut file = None;
                let mut args = None;
                let mut script = None;
                let mut keep = None;
                let mut comment = None;
                let mut extensions = Extensions::new();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "file" => set_opt_once(&mut file, "file", &mut map)?,
                        "args" => set_opt_once(&mut args, "args", &mut map)?,
                        "script" => set_opt_once(&mut script, "script", &mut map)?,
                        "keep" => set_opt_once(&mut keep, "keep", &mut map)?,
                        "_comment" => set_opt_once(&mut comment, "_comment", &mut map)?,
                        _ => {
                            extensions.insert(key, map.next_value()?);
                        }
                    }
                }
                Ok(Installer {
                    file: file.flatten(),
                    args: args.flatten(),
                    script: script.flatten(),
                    keep: keep.flatten(),
                    comment: comment.flatten(),
                    extensions,
                })
            }
        }
        deserializer.deserialize_map(InstallerVisitor)
    }
}

impl Installer {
    pub(super) fn validate(&self, prefix: &str) -> Result<(), Error> {
        if let Some(file) = &self.file {
            nonempty(file, &format!("{prefix}file"))?;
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PowerShellModule {
    pub name: Option<String>,
    pub extensions: Extensions,
}

impl Serialize for PowerShellModule {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        serialize_opt(&mut map, "name", &self.name)?;
        serialize_extensions(&mut map, &self.extensions)?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for PowerShellModule {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ModuleVisitor;
        impl<'de> Visitor<'de> for ModuleVisitor {
            type Value = PowerShellModule;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("struct PowerShellModule")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut name = None;
                let mut extensions = Extensions::new();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "name" => set_opt_once(&mut name, "name", &mut map)?,
                        _ => {
                            extensions.insert(key, map.next_value()?);
                        }
                    }
                }
                Ok(PowerShellModule {
                    name: name.flatten(),
                    extensions,
                })
            }
        }
        deserializer.deserialize_map(ModuleVisitor)
    }
}

/// Record a required or non-optional map field at most once.
pub(super) fn set_once<'de, T, A>(
    slot: &mut Option<T>,
    field: &'static str,
    map: &mut A,
) -> Result<(), A::Error>
where
    T: Deserialize<'de>,
    A: MapAccess<'de>,
{
    if slot.is_some() {
        return Err(de::Error::duplicate_field(field));
    }
    *slot = Some(map.next_value()?);
    Ok(())
}

/// Record an optional map field at most once while preserving explicit JSON null.
pub(super) fn set_opt_once<'de, T, A>(
    slot: &mut Option<Option<T>>,
    field: &'static str,
    map: &mut A,
) -> Result<(), A::Error>
where
    T: Deserialize<'de>,
    A: MapAccess<'de>,
{
    if slot.is_some() {
        return Err(de::Error::duplicate_field(field));
    }
    *slot = Some(map.next_value()?);
    Ok(())
}

/// Serialize an optional field only when present.
pub(super) fn serialize_opt<T, M>(
    map: &mut M,
    key: &'static str,
    value: &Option<T>,
) -> Result<(), M::Error>
where
    T: Serialize,
    M: SerializeMap,
{
    if let Some(value) = value {
        map.serialize_entry(key, value)?;
    }
    Ok(())
}

/// Serialize preserved unknown extension fields into the current map.
pub(super) fn serialize_extensions<M: SerializeMap>(
    map: &mut M,
    extensions: &Extensions,
) -> Result<(), M::Error> {
    for (key, value) in extensions {
        map.serialize_entry(key, value)?;
    }
    Ok(())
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
