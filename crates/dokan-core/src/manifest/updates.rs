use std::collections::BTreeMap;

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, MapAccess, Visitor},
    ser::SerializeMap,
};

use crate::{
    Architecture, Error,
    manifest::{
        StringList,
        fields::{
            Entries, Extensions, Installer, License, PowerShellModule, Shortcuts,
            collect_extensions, serialize_extensions, serialize_opt, set_once, set_opt_once,
        },
    },
};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum CheckVersion {
    Pattern(String),
    Rules(Box<CheckVersionRules>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckVersionRules {
    pub github: Option<String>,
    pub url: Option<String>,
    pub re: Option<String>,
    pub regex: Option<String>,
    pub jp: Option<String>,
    pub jsonpath: Option<String>,
    pub xpath: Option<String>,
    pub reverse: Option<bool>,
    pub replace: Option<String>,
    pub useragent: Option<String>,
    pub script: Option<StringList>,
    pub sourceforge: Option<SourceForge>,
    pub extensions: Extensions,
}

impl Serialize for CheckVersionRules {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        serialize_opt(&mut map, "github", &self.github)?;
        serialize_opt(&mut map, "url", &self.url)?;
        serialize_opt(&mut map, "re", &self.re)?;
        serialize_opt(&mut map, "regex", &self.regex)?;
        serialize_opt(&mut map, "jp", &self.jp)?;
        serialize_opt(&mut map, "jsonpath", &self.jsonpath)?;
        serialize_opt(&mut map, "xpath", &self.xpath)?;
        serialize_opt(&mut map, "reverse", &self.reverse)?;
        serialize_opt(&mut map, "replace", &self.replace)?;
        serialize_opt(&mut map, "useragent", &self.useragent)?;
        serialize_opt(&mut map, "script", &self.script)?;
        serialize_opt(&mut map, "sourceforge", &self.sourceforge)?;
        serialize_extensions(&mut map, &self.extensions)?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for CheckVersionRules {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RulesVisitor;
        impl<'de> Visitor<'de> for RulesVisitor {
            type Value = CheckVersionRules;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("struct CheckVersionRules")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut github = None;
                let mut url = None;
                let mut re = None;
                let mut regex = None;
                let mut jp = None;
                let mut jsonpath = None;
                let mut xpath = None;
                let mut reverse = None;
                let mut replace = None;
                let mut useragent = None;
                let mut script = None;
                let mut sourceforge = None;
                let mut extensions = Extensions::new();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "github" => set_opt_once(&mut github, "github", &mut map)?,
                        "url" => set_opt_once(&mut url, "url", &mut map)?,
                        "re" => set_opt_once(&mut re, "re", &mut map)?,
                        "regex" => set_opt_once(&mut regex, "regex", &mut map)?,
                        "jp" => set_opt_once(&mut jp, "jp", &mut map)?,
                        "jsonpath" => set_opt_once(&mut jsonpath, "jsonpath", &mut map)?,
                        "xpath" => set_opt_once(&mut xpath, "xpath", &mut map)?,
                        "reverse" => set_opt_once(&mut reverse, "reverse", &mut map)?,
                        "replace" => set_opt_once(&mut replace, "replace", &mut map)?,
                        "useragent" => set_opt_once(&mut useragent, "useragent", &mut map)?,
                        "script" => set_opt_once(&mut script, "script", &mut map)?,
                        "sourceforge" => set_opt_once(&mut sourceforge, "sourceforge", &mut map)?,
                        _ => {
                            extensions.insert(key, map.next_value()?);
                        }
                    }
                }
                Ok(CheckVersionRules {
                    github: github.flatten(),
                    url: url.flatten(),
                    re: re.flatten(),
                    regex: regex.flatten(),
                    jp: jp.flatten(),
                    jsonpath: jsonpath.flatten(),
                    xpath: xpath.flatten(),
                    reverse: reverse.flatten(),
                    replace: replace.flatten(),
                    useragent: useragent.flatten(),
                    script: script.flatten(),
                    sourceforge: sourceforge.flatten(),
                    extensions,
                })
            }
        }
        deserializer.deserialize_map(RulesVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceForge {
    Project(String),
    Details {
        project: Option<String>,
        path: Option<String>,
        extensions: Extensions,
    },
}

impl Serialize for SourceForge {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Project(project) => serializer.serialize_str(project),
            Self::Details {
                project,
                path,
                extensions,
            } => {
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry("project", project)?;
                map.serialize_entry("path", path)?;
                serialize_extensions(&mut map, extensions)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for SourceForge {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SourceForgeVisitor;
        impl<'de> Visitor<'de> for SourceForgeVisitor {
            type Value = SourceForge;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("string or SourceForge object")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(SourceForge::Project(value.to_owned()))
            }
            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(SourceForge::Project(value))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut project = None;
                let mut path = None;
                let mut extensions = Extensions::new();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "project" => set_opt_once(&mut project, "project", &mut map)?,
                        "path" => set_opt_once(&mut path, "path", &mut map)?,
                        _ => {
                            extensions.insert(key, map.next_value()?);
                        }
                    }
                }
                Ok(SourceForge::Details {
                    project: project.flatten(),
                    path: path.flatten(),
                    extensions,
                })
            }
        }
        deserializer.deserialize_any(SourceForgeVisitor)
    }
}

impl CheckVersion {
    pub(super) fn validate(&self, prefix: &str) -> Result<(), Error> {
        if let Self::Rules(rules) = self
            && let Some(script) = &rules.script
            && script.as_slice().is_empty()
        {
            return Err(Error::InvalidField {
                field: format!("{prefix}script"),
                reason: "checkver script arrays must contain at least one string",
            });
        }
        Ok(())
    }

    pub(super) fn collect_unknown(&self, prefix: &str, fields: &mut Vec<String>) {
        if let Self::Rules(rules) = self {
            collect_extensions(&rules.extensions, prefix, fields);
            if let Some(SourceForge::Details { extensions, .. }) = &rules.sourceforge {
                collect_extensions(extensions, &format!("{prefix}sourceforge."), fields);
            }
        }
    }

    pub(super) fn has_script(&self) -> bool {
        matches!(self, Self::Rules(rules) if rules.script.is_some())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoUpdate {
    pub architecture: BTreeMap<Architecture, UpdateFields>,
    pub fields: UpdateFields,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateFields {
    pub url: Option<StringList>,
    pub hash: Option<HashSources>,
    pub bin: Option<Entries>,
    pub env_add_path: Option<StringList>,
    pub env_set: Option<BTreeMap<String, String>>,
    pub extract_dir: Option<StringList>,
    pub installer: Option<Installer>,
    pub shortcuts: Option<Shortcuts>,
    pub license: Option<License>,
    pub notes: Option<StringList>,
    pub persist: Option<Entries>,
    pub psmodule: Option<PowerShellModule>,
    pub extensions: Extensions,
}

#[derive(Default)]
struct UpdateFieldsBuilder {
    url: Option<Option<StringList>>,
    hash: Option<Option<HashSources>>,
    bin: Option<Option<Entries>>,
    env_add_path: Option<Option<StringList>>,
    env_set: Option<Option<BTreeMap<String, String>>>,
    extract_dir: Option<Option<StringList>>,
    installer: Option<Option<Installer>>,
    shortcuts: Option<Option<Shortcuts>>,
    license: Option<Option<License>>,
    notes: Option<Option<StringList>>,
    persist: Option<Option<Entries>>,
    psmodule: Option<Option<PowerShellModule>>,
    extensions: Extensions,
}

impl UpdateFieldsBuilder {
    fn insert<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<bool, A::Error> {
        match key {
            "url" => set_opt_once(&mut self.url, "url", map)?,
            "hash" => set_opt_once(&mut self.hash, "hash", map)?,
            "bin" => set_opt_once(&mut self.bin, "bin", map)?,
            "env_add_path" => set_opt_once(&mut self.env_add_path, "env_add_path", map)?,
            "env_set" => set_opt_once(&mut self.env_set, "env_set", map)?,
            "extract_dir" => set_opt_once(&mut self.extract_dir, "extract_dir", map)?,
            "installer" => set_opt_once(&mut self.installer, "installer", map)?,
            "shortcuts" => set_opt_once(&mut self.shortcuts, "shortcuts", map)?,
            "license" => set_opt_once(&mut self.license, "license", map)?,
            "notes" => set_opt_once(&mut self.notes, "notes", map)?,
            "persist" => set_opt_once(&mut self.persist, "persist", map)?,
            "psmodule" => set_opt_once(&mut self.psmodule, "psmodule", map)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn finish(self) -> UpdateFields {
        UpdateFields {
            url: self.url.flatten(),
            hash: self.hash.flatten(),
            bin: self.bin.flatten(),
            env_add_path: self.env_add_path.flatten(),
            env_set: self.env_set.flatten(),
            extract_dir: self.extract_dir.flatten(),
            installer: self.installer.flatten(),
            shortcuts: self.shortcuts.flatten(),
            license: self.license.flatten(),
            notes: self.notes.flatten(),
            persist: self.persist.flatten(),
            psmodule: self.psmodule.flatten(),
            extensions: self.extensions,
        }
    }
}

fn serialize_update_fields<M: SerializeMap>(
    map: &mut M,
    fields: &UpdateFields,
) -> Result<(), M::Error> {
    serialize_opt(map, "url", &fields.url)?;
    serialize_opt(map, "hash", &fields.hash)?;
    serialize_opt(map, "bin", &fields.bin)?;
    serialize_opt(map, "env_add_path", &fields.env_add_path)?;
    serialize_opt(map, "env_set", &fields.env_set)?;
    serialize_opt(map, "extract_dir", &fields.extract_dir)?;
    serialize_opt(map, "installer", &fields.installer)?;
    serialize_opt(map, "shortcuts", &fields.shortcuts)?;
    serialize_opt(map, "license", &fields.license)?;
    serialize_opt(map, "notes", &fields.notes)?;
    serialize_opt(map, "persist", &fields.persist)?;
    serialize_opt(map, "psmodule", &fields.psmodule)?;
    serialize_extensions(map, &fields.extensions)
}

impl Serialize for AutoUpdate {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("architecture", &self.architecture)?;
        serialize_update_fields(&mut map, &self.fields)?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for AutoUpdate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct AutoUpdateVisitor;
        impl<'de> Visitor<'de> for AutoUpdateVisitor {
            type Value = AutoUpdate;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("struct AutoUpdate")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut architecture = None;
                let mut fields = UpdateFieldsBuilder::default();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "architecture" {
                        set_once(&mut architecture, "architecture", &mut map)?;
                    } else if !fields.insert(&key, &mut map)? {
                        fields.extensions.insert(key, map.next_value()?);
                    }
                }
                Ok(AutoUpdate {
                    architecture: architecture.unwrap_or_default(),
                    fields: fields.finish(),
                })
            }
        }
        deserializer.deserialize_map(AutoUpdateVisitor)
    }
}

impl Serialize for UpdateFields {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        serialize_update_fields(&mut map, self)?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for UpdateFields {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UpdateFieldsVisitor;
        impl<'de> Visitor<'de> for UpdateFieldsVisitor {
            type Value = UpdateFields;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("struct UpdateFields")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = UpdateFieldsBuilder::default();
                while let Some(key) = map.next_key::<String>()? {
                    if !fields.insert(&key, &mut map)? {
                        fields.extensions.insert(key, map.next_value()?);
                    }
                }
                Ok(fields.finish())
            }
        }
        deserializer.deserialize_map(UpdateFieldsVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum HashSources {
    One(Box<HashExtraction>),
    Many(Vec<HashExtraction>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HashExtraction {
    pub url: Option<String>,
    pub find: Option<String>,
    pub regex: Option<String>,
    pub jp: Option<String>,
    pub jsonpath: Option<String>,
    pub xpath: Option<String>,
    pub mode: Option<String>,
    pub algorithm: Option<String>,
    pub extensions: Extensions,
}

impl Serialize for HashExtraction {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        serialize_opt(&mut map, "url", &self.url)?;
        serialize_opt(&mut map, "find", &self.find)?;
        serialize_opt(&mut map, "regex", &self.regex)?;
        serialize_opt(&mut map, "jp", &self.jp)?;
        serialize_opt(&mut map, "jsonpath", &self.jsonpath)?;
        serialize_opt(&mut map, "xpath", &self.xpath)?;
        serialize_opt(&mut map, "mode", &self.mode)?;
        serialize_opt(&mut map, "type", &self.algorithm)?;
        serialize_extensions(&mut map, &self.extensions)?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for HashExtraction {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HashVisitor;
        impl<'de> Visitor<'de> for HashVisitor {
            type Value = HashExtraction;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("struct HashExtraction")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut url = None;
                let mut find = None;
                let mut regex = None;
                let mut jp = None;
                let mut jsonpath = None;
                let mut xpath = None;
                let mut mode = None;
                let mut algorithm = None;
                let mut extensions = Extensions::new();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "url" => set_opt_once(&mut url, "url", &mut map)?,
                        "find" => set_opt_once(&mut find, "find", &mut map)?,
                        "regex" => set_opt_once(&mut regex, "regex", &mut map)?,
                        "jp" => set_opt_once(&mut jp, "jp", &mut map)?,
                        "jsonpath" => set_opt_once(&mut jsonpath, "jsonpath", &mut map)?,
                        "xpath" => set_opt_once(&mut xpath, "xpath", &mut map)?,
                        "mode" => set_opt_once(&mut mode, "mode", &mut map)?,
                        "type" => set_opt_once(&mut algorithm, "type", &mut map)?,
                        _ => {
                            extensions.insert(key, map.next_value()?);
                        }
                    }
                }
                Ok(HashExtraction {
                    url: url.flatten(),
                    find: find.flatten(),
                    regex: regex.flatten(),
                    jp: jp.flatten(),
                    jsonpath: jsonpath.flatten(),
                    xpath: xpath.flatten(),
                    mode: mode.flatten(),
                    algorithm: algorithm.flatten(),
                    extensions,
                })
            }
        }
        deserializer.deserialize_map(HashVisitor)
    }
}

impl AutoUpdate {
    pub(super) fn validate(&self, prefix: &str) -> Result<(), Error> {
        self.fields.validate(prefix)?;
        for (arch, fields) in &self.architecture {
            fields.validate(&format!("{prefix}architecture.{}.", arch.as_str()))?;
        }
        Ok(())
    }

    pub(super) fn collect_unknown(&self, prefix: &str, fields: &mut Vec<String>) {
        self.fields.collect_unknown(prefix, fields);
        for (arch, overrides) in &self.architecture {
            overrides.collect_unknown(&format!("{prefix}architecture.{}.", arch.as_str()), fields);
        }
    }
}

impl UpdateFields {
    fn validate(&self, prefix: &str) -> Result<(), Error> {
        for (name, value) in [
            ("url", &self.url),
            ("env_add_path", &self.env_add_path),
            ("extract_dir", &self.extract_dir),
        ] {
            if let Some(value) = value {
                value.validate(&format!("{prefix}{name}"))?;
            }
        }
        if let Some(value) = &self.license {
            value.validate(&format!("{prefix}license"))?;
        }
        if let Some(value) = &self.bin {
            value.validate(&format!("{prefix}bin"), 3)?;
        }
        if let Some(value) = &self.persist {
            value.validate(&format!("{prefix}persist"), 2)?;
        }
        if let Some(value) = &self.shortcuts {
            value.validate(&format!("{prefix}shortcuts"))?;
        }
        if let Some(value) = &self.installer {
            value.validate(&format!("{prefix}installer."))?;
        }
        if matches!(&self.hash, Some(HashSources::Many(values)) if values.is_empty()) {
            return super::fields::invalid(
                &format!("{prefix}hash"),
                "must contain at least one hash source",
            );
        }
        Ok(())
    }

    fn collect_unknown(&self, prefix: &str, fields: &mut Vec<String>) {
        collect_extensions(&self.extensions, prefix, fields);
        if let Some(value) = &self.installer {
            collect_extensions(&value.extensions, &format!("{prefix}installer."), fields);
        }
        if let Some(value) = &self.license {
            value.collect_unknown(&format!("{prefix}license."), fields);
        }
        if let Some(value) = &self.psmodule {
            collect_extensions(&value.extensions, &format!("{prefix}psmodule."), fields);
        }
        match &self.hash {
            Some(HashSources::One(value)) => {
                collect_extensions(&value.extensions, &format!("{prefix}hash."), fields)
            }
            Some(HashSources::Many(values)) => {
                for (index, value) in values.iter().enumerate() {
                    collect_extensions(
                        &value.extensions,
                        &format!("{prefix}hash[{index}]."),
                        fields,
                    );
                }
            }
            None => (),
        }
    }
}
