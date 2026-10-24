use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    Architecture, Error,
    manifest::{
        StringList,
        fields::{
            Entries, Extensions, Installer, License, PowerShellModule, Shortcuts,
            collect_extensions,
        },
    },
};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum CheckVersion {
    Pattern(String),
    Rules(Box<CheckVersionRules>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct CheckVersionRules {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub re: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jsonpath: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xpath: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reverse: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub useragent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<StringList>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sourceforge: Option<SourceForge>,
    #[serde(flatten)]
    pub extensions: Extensions,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum SourceForge {
    Project(String),
    Details {
        project: Option<String>,
        path: Option<String>,
        #[serde(flatten)]
        extensions: Extensions,
    },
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct AutoUpdate {
    #[serde(default)]
    pub architecture: BTreeMap<Architecture, UpdateFields>,
    #[serde(flatten)]
    pub fields: UpdateFields,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct UpdateFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<StringList>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<HashSources>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bin: Option<Entries>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_add_path: Option<StringList>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_set: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extract_dir: Option<StringList>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer: Option<Installer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortcuts: Option<Shortcuts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<License>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<StringList>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persist: Option<Entries>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub psmodule: Option<PowerShellModule>,
    #[serde(flatten)]
    pub extensions: Extensions,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum HashSources {
    One(Box<HashExtraction>),
    Many(Vec<HashExtraction>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct HashExtraction {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub find: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jsonpath: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xpath: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(rename = "type")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<String>,
    #[serde(flatten)]
    pub extensions: Extensions,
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
