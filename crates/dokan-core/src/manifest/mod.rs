pub mod fields;
pub(crate) mod remote;
pub mod schema;
pub mod updates;

use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

pub use fields::{BinaryInfo, PersistInfo, StringList};
pub use remote::{RemoteManifestError, load_remote};
pub use schema::{SchemaRule, SchemaValidationError, SchemaViolation};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, MapAccess, Visitor},
    ser::SerializeMap,
};
use serde_json::Value;

use crate::{
    Error,
    manifest::{
        fields::{
            Entries, Extensions, Installer, License, LicenseInfo, PowerShellModule, ShortcutInfo,
            Shortcuts, collect_extensions, serialize_extensions, set_once, set_opt_once, strings,
        },
        updates::{AutoUpdate, CheckVersion},
    },
};

pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024; // 1 MB

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Architecture {
    #[serde(rename = "32bit")]
    X86,
    #[serde(rename = "64bit")]
    X64,
    #[serde(rename = "arm64")]
    Arm64,
}

impl Architecture {
    pub fn as_str(self) -> &'static str {
        match self {
            Architecture::X86 => "32bit",
            Architecture::X64 => "64bit",
            Architecture::Arm64 => "arm64",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Manifest {
    pub version: String,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub license: Option<License>,
    pub depends: Option<StringList>,
    pub persist: Option<Entries>,
    pub notes: Option<StringList>,
    pub suggest: Option<BTreeMap<String, StringList>>,
    pub psmodule: Option<PowerShellModule>,
    pub autoupdate: Option<AutoUpdate>,
    pub cookie: Option<BTreeMap<String, String>>,
    pub schema: Option<String>,
    pub comments: Option<StringList>,
    pub legacy_comments: Option<StringList>,
    pub architecture: BTreeMap<Architecture, InstallFields>,
    pub installation: InstallFields,
}

/// Properties that may be supplied generically or for an architecture.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallFields {
    pub url: Option<StringList>,
    pub hash: Option<StringList>,
    pub bin: Option<Entries>,
    pub env_add_path: Option<StringList>,
    pub env_set: Option<BTreeMap<String, String>>,
    pub extract_dir: Option<StringList>,
    pub extract_to: Option<StringList>,
    pub innosetup: Option<bool>,
    pub installer: Option<Installer>,
    pub uninstaller: Option<Installer>,
    pub pre_install: Option<StringList>,
    pub post_install: Option<StringList>,
    pub pre_uninstall: Option<StringList>,
    pub post_uninstall: Option<StringList>,
    pub shortcuts: Option<Shortcuts>,
    pub checkver: Option<CheckVersion>,
    pub extensions: Extensions,
}

#[derive(Default)]
struct InstallFieldsBuilder {
    url: Option<Option<StringList>>,
    hash: Option<Option<StringList>>,
    bin: Option<Option<Entries>>,
    env_add_path: Option<Option<StringList>>,
    env_set: Option<Option<BTreeMap<String, String>>>,
    extract_dir: Option<Option<StringList>>,
    extract_to: Option<Option<StringList>>,
    innosetup: Option<Option<bool>>,
    installer: Option<Option<Installer>>,
    uninstaller: Option<Option<Installer>>,
    pre_install: Option<Option<StringList>>,
    post_install: Option<Option<StringList>>,
    pre_uninstall: Option<Option<StringList>>,
    post_uninstall: Option<Option<StringList>>,
    shortcuts: Option<Option<Shortcuts>>,
    checkver: Option<Option<CheckVersion>>,
    extensions: Extensions,
}

impl InstallFieldsBuilder {
    /// Capture one installation field if recognized, returning whether it matched.
    fn insert<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<bool, A::Error> {
        match key {
            "url" => set_opt_once(&mut self.url, "url", map)?,
            "hash" => set_opt_once(&mut self.hash, "hash", map)?,
            "bin" => set_opt_once(&mut self.bin, "bin", map)?,
            "env_add_path" => set_opt_once(&mut self.env_add_path, "env_add_path", map)?,
            "env_set" => set_opt_once(&mut self.env_set, "env_set", map)?,
            "extract_dir" => set_opt_once(&mut self.extract_dir, "extract_dir", map)?,
            "extract_to" => set_opt_once(&mut self.extract_to, "extract_to", map)?,
            "innosetup" => set_opt_once(&mut self.innosetup, "innosetup", map)?,
            "installer" => set_opt_once(&mut self.installer, "installer", map)?,
            "uninstaller" => set_opt_once(&mut self.uninstaller, "uninstaller", map)?,
            "pre_install" => set_opt_once(&mut self.pre_install, "pre_install", map)?,
            "post_install" => set_opt_once(&mut self.post_install, "post_install", map)?,
            "pre_uninstall" => set_opt_once(&mut self.pre_uninstall, "pre_uninstall", map)?,
            "post_uninstall" => set_opt_once(&mut self.post_uninstall, "post_uninstall", map)?,
            "shortcuts" => set_opt_once(&mut self.shortcuts, "shortcuts", map)?,
            "checkver" => set_opt_once(&mut self.checkver, "checkver", map)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn finish(self) -> InstallFields {
        InstallFields {
            url: self.url.flatten(),
            hash: self.hash.flatten(),
            bin: self.bin.flatten(),
            env_add_path: self.env_add_path.flatten(),
            env_set: self.env_set.flatten(),
            extract_dir: self.extract_dir.flatten(),
            extract_to: self.extract_to.flatten(),
            innosetup: self.innosetup.flatten(),
            installer: self.installer.flatten(),
            uninstaller: self.uninstaller.flatten(),
            pre_install: self.pre_install.flatten(),
            post_install: self.post_install.flatten(),
            pre_uninstall: self.pre_uninstall.flatten(),
            post_uninstall: self.post_uninstall.flatten(),
            shortcuts: self.shortcuts.flatten(),
            checkver: self.checkver.flatten(),
            extensions: self.extensions,
        }
    }
}

impl Serialize for InstallFields {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("url", &self.url)?;
        map.serialize_entry("hash", &self.hash)?;
        map.serialize_entry("bin", &self.bin)?;
        map.serialize_entry("env_add_path", &self.env_add_path)?;
        map.serialize_entry("env_set", &self.env_set)?;
        map.serialize_entry("extract_dir", &self.extract_dir)?;
        map.serialize_entry("extract_to", &self.extract_to)?;
        map.serialize_entry("innosetup", &self.innosetup)?;
        map.serialize_entry("installer", &self.installer)?;
        map.serialize_entry("uninstaller", &self.uninstaller)?;
        map.serialize_entry("pre_install", &self.pre_install)?;
        map.serialize_entry("post_install", &self.post_install)?;
        map.serialize_entry("pre_uninstall", &self.pre_uninstall)?;
        map.serialize_entry("post_uninstall", &self.post_uninstall)?;
        map.serialize_entry("shortcuts", &self.shortcuts)?;
        map.serialize_entry("checkver", &self.checkver)?;
        serialize_extensions(&mut map, &self.extensions)?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for InstallFields {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct InstallFieldsVisitor;
        impl<'de> Visitor<'de> for InstallFieldsVisitor {
            type Value = InstallFields;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("struct InstallFields")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut builder = InstallFieldsBuilder::default();
                while let Some(key) = map.next_key::<String>()? {
                    if !builder.insert(&key, &mut map)? {
                        builder.extensions.insert(key, map.next_value()?);
                    }
                }
                Ok(builder.finish())
            }
        }
        deserializer.deserialize_map(InstallFieldsVisitor)
    }
}

impl<'de> Deserialize<'de> for Manifest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ManifestVisitor;
        impl<'de> Visitor<'de> for ManifestVisitor {
            type Value = Manifest;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("struct Manifest")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut version = None;
                let mut description = None;
                let mut homepage = None;
                let mut license = None;
                let mut depends = None;
                let mut persist = None;
                let mut notes = None;
                let mut suggest = None;
                let mut psmodule = None;
                let mut autoupdate = None;
                let mut cookie = None;
                let mut schema = None;
                let mut comments = None;
                let mut legacy_comments = None;
                let mut architecture = None;
                let mut installation = InstallFieldsBuilder::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "version" => set_once(&mut version, "version", &mut map)?,
                        "description" => set_opt_once(&mut description, "description", &mut map)?,
                        "homepage" => set_opt_once(&mut homepage, "homepage", &mut map)?,
                        "license" => set_opt_once(&mut license, "license", &mut map)?,
                        "depends" => set_opt_once(&mut depends, "depends", &mut map)?,
                        "persist" => set_opt_once(&mut persist, "persist", &mut map)?,
                        "notes" => set_opt_once(&mut notes, "notes", &mut map)?,
                        "suggest" => set_opt_once(&mut suggest, "suggest", &mut map)?,
                        "psmodule" => set_opt_once(&mut psmodule, "psmodule", &mut map)?,
                        "autoupdate" => set_opt_once(&mut autoupdate, "autoupdate", &mut map)?,
                        "cookie" => set_opt_once(&mut cookie, "cookie", &mut map)?,
                        "$schema" => set_opt_once(&mut schema, "$schema", &mut map)?,
                        "##" => set_opt_once(&mut comments, "##", &mut map)?,
                        "_comment" => {
                            set_opt_once(&mut legacy_comments, "_comment", &mut map)?;
                        }
                        "architecture" => set_once(&mut architecture, "architecture", &mut map)?,
                        _ => {
                            if !installation.insert(&key, &mut map)? {
                                installation.extensions.insert(key, map.next_value()?);
                            }
                        }
                    }
                }
                Ok(Manifest {
                    version: version.ok_or_else(|| de::Error::missing_field("version"))?,
                    description: description.flatten(),
                    homepage: homepage.flatten(),
                    license: license.flatten(),
                    depends: depends.flatten(),
                    persist: persist.flatten(),
                    notes: notes.flatten(),
                    suggest: suggest.flatten(),
                    psmodule: psmodule.flatten(),
                    autoupdate: autoupdate.flatten(),
                    cookie: cookie.flatten(),
                    schema: schema.flatten(),
                    comments: comments.flatten(),
                    legacy_comments: legacy_comments.flatten(),
                    architecture: architecture.unwrap_or_default(),
                    installation: installation.finish(),
                })
            }
        }
        deserializer.deserialize_map(ManifestVisitor)
    }
}

/// A parsed manifest with its original JSON values, including unmodeled fields.
#[derive(Debug)]
pub struct LoadedManifest {
    name: String,
    document: Value,
    manifest: Manifest,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ManifestInfo {
    pub schema_version: u32,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub license: Option<LicenseInfo>,
    pub dependencies: Vec<String>,
    pub downloads: BTreeMap<String, DownloadInfo>,
    pub installation: BTreeMap<String, InstallationInfo>,
    pub persist: Vec<PersistInfo>,
    pub notes: Vec<String>,
    pub suggestions: BTreeMap<String, Vec<String>>,
    pub psmodule: Option<PowerShellModule>,
    pub autoupdate: Option<AutoUpdate>,
    pub script_hooks: Vec<String>,
    pub unknown_fields: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct DownloadInfo {
    pub urls: Vec<String>,
    pub hashes: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct InstallationInfo {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub binaries: Vec<BinaryInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env_add_path: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env_set: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extract_dir: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extract_to: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub innosetup: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer: Option<Installer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uninstaller: Option<Installer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pre_install: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub post_install: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pre_uninstall: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub post_uninstall: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shortcuts: Vec<ShortcutInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkver: Option<CheckVersion>,
}

fn prefer<'a, T>(value: &'a Option<T>, fallback: &'a Option<T>) -> Option<&'a T> {
    value.as_ref().or(fallback.as_ref())
}

impl InstallFields {
    fn downloads(&self, fallback: &Self) -> DownloadInfo {
        DownloadInfo {
            urls: strings(prefer(&self.url, &fallback.url)),
            hashes: strings(prefer(&self.hash, &fallback.hash)),
        }
    }

    fn info(&self, fallback: &Self) -> InstallationInfo {
        InstallationInfo {
            binaries: prefer(&self.bin, &fallback.bin).map_or_else(Vec::new, Entries::binaries),
            env_add_path: strings(prefer(&self.env_add_path, &fallback.env_add_path)),
            env_set: prefer(&self.env_set, &fallback.env_set)
                .cloned()
                .unwrap_or_default(),
            extract_dir: strings(prefer(&self.extract_dir, &fallback.extract_dir)),
            extract_to: strings(prefer(&self.extract_to, &fallback.extract_to)),
            innosetup: prefer(&self.innosetup, &fallback.innosetup).copied(),
            installer: prefer(&self.installer, &fallback.installer).cloned(),
            uninstaller: prefer(&self.uninstaller, &fallback.uninstaller).cloned(),
            pre_install: strings(prefer(&self.pre_install, &fallback.pre_install)),
            post_install: strings(prefer(&self.post_install, &fallback.post_install)),
            pre_uninstall: strings(prefer(&self.pre_uninstall, &fallback.pre_uninstall)),
            post_uninstall: strings(prefer(&self.post_uninstall, &fallback.post_uninstall)),
            shortcuts: prefer(&self.shortcuts, &fallback.shortcuts)
                .map_or_else(Vec::new, Shortcuts::info),
            checkver: prefer(&self.checkver, &fallback.checkver).cloned(),
        }
    }

    fn validate(&self, prefix: &str) -> Result<(), Error> {
        for (field, value) in [
            ("url", &self.url),
            ("hash", &self.hash),
            ("env_add_path", &self.env_add_path),
        ] {
            if let Some(value) = value {
                value.validate(&format!("{prefix}{field}"))?;
            }
        }

        if let Some(bin) = &self.bin {
            bin.validate(&format!("{prefix}bin"), 3)?;
        }
        if let Some(shortcuts) = &self.shortcuts {
            shortcuts.validate(&format!("{prefix}shortcuts"))?;
        }

        for (field, value) in [
            ("installer", &self.installer),
            ("uninstaller", &self.uninstaller),
        ] {
            if let Some(value) = value {
                value.validate(&format!("{prefix}{field}."))?;
            }
        }

        if let Some(checkver) = &self.checkver {
            checkver.validate(&format!("{prefix}checkver."))?;
        }

        Ok(())
    }

    fn collect_hooks(&self, prefix: &str, hooks: &mut Vec<String>) {
        for (field, value) in [
            ("pre_install", &self.pre_install),
            ("post_install", &self.post_install),
            ("pre_uninstall", &self.pre_uninstall),
            ("post_uninstall", &self.post_uninstall),
        ] {
            if value.is_some() {
                hooks.push(format!("{prefix}{field}"));
            }
        }

        for (field, value) in [
            ("installer", &self.installer),
            ("uninstaller", &self.uninstaller),
        ] {
            if value.as_ref().is_some_and(|v| v.script.is_some()) {
                hooks.push(format!("{prefix}{field}.script"));
            }
        }

        if self.checkver.as_ref().is_some_and(CheckVersion::has_script) {
            hooks.push(format!("{prefix}checkver.script"));
        }
    }

    fn collect_unknown(&self, prefix: &str, fields: &mut Vec<String>) {
        collect_extensions(&self.extensions, prefix, fields);

        for (field, value) in [
            ("installer", &self.installer),
            ("uninstaller", &self.uninstaller),
        ] {
            if let Some(value) = value {
                collect_extensions(&value.extensions, &format!("{prefix}{field}."), fields);
            }
        }

        if let Some(checkver) = &self.checkver {
            checkver.collect_unknown(&format!("{prefix}checkver."), fields);
        }
    }
}

impl LoadedManifest {
    /// Read a local file, deriving its package name from the file stem.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or(Error::InvalidName)?;
        Self::from_named_path(name, path)
    }

    /// A repository identify may differ from the local filename, so this method allows an explicit name to be supplied.
    pub(crate) fn from_named_path(name: &str, path: &Path) -> Result<Self, Error> {
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|file| file.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|source| Error::ReadManifest {
                path: path.to_owned(),
                source,
            })?;
        Self::from_slice(name, &bytes)
    }

    /// Parse an explicitly named manifest without filesystem or process access.
    pub fn from_slice(name: &str, bytes: &[u8]) -> Result<Self, Error> {
        if name.trim().is_empty() {
            return Err(Error::InvalidName);
        }
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(Error::ManifestTooLarge {
                limit: MAX_MANIFEST_BYTES,
            });
        }
        let document: Value = serde_json::from_slice(bytes)?;
        let manifest = Manifest::deserialize(&document)?;
        let loaded = Self {
            name: name.to_owned(),
            document,
            manifest,
        };
        loaded.validate()?;
        Ok(loaded)
    }

    pub fn document(&self) -> &Value {
        &self.document
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Bind an operation identity without copying or reparsing the captured recipe.
    pub(crate) fn with_name(mut self, name: String) -> Self {
        self.name = name;
        self
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn info(&self) -> ManifestInfo {
        let manifest = &self.manifest;
        let root = &manifest.installation;
        let mut downloads = BTreeMap::new();
        if root.url.is_some() || root.hash.is_some() {
            downloads.insert("default".to_owned(), root.downloads(root));
        }

        let mut installation = BTreeMap::from([("default".to_owned(), root.info(root))]);
        let mut script_hooks = Vec::new();
        let unknown_fields = self.unknown_fields(None);
        root.collect_hooks("", &mut script_hooks);

        for (arch, overrides) in &manifest.architecture {
            downloads.insert(arch.as_str().to_owned(), overrides.downloads(root));
            installation.insert(arch.as_str().to_owned(), overrides.info(root));
            overrides.collect_hooks(
                &format!("architecture.{}.", arch.as_str()),
                &mut script_hooks,
            );
        }

        script_hooks.sort_unstable();

        ManifestInfo {
            schema_version: 1,
            name: self.name.clone(),
            version: manifest.version.clone(),
            description: manifest.description.clone(),
            homepage: manifest.homepage.clone(),
            license: manifest.license.as_ref().map(License::info),
            dependencies: strings(manifest.depends.as_ref()),
            downloads,
            installation,
            persist: manifest
                .persist
                .as_ref()
                .map_or_else(Vec::new, Entries::persists),
            notes: strings(manifest.notes.as_ref()),
            suggestions: manifest
                .suggest
                .iter()
                .flat_map(|values| values.iter())
                .map(|(key, value)| (key.clone(), value.as_slice().to_vec()))
                .collect(),
            psmodule: manifest.psmodule.clone(),
            autoupdate: manifest.autoupdate.clone(),
            script_hooks,
            unknown_fields,
        }
    }

    pub(crate) fn unknown_fields(&self, selected: Option<Architecture>) -> Vec<String> {
        let manifest = &self.manifest;
        let mut unknown_fields = Vec::new();
        manifest
            .installation
            .collect_unknown("", &mut unknown_fields);

        for (arch, fields) in &manifest.architecture {
            if selected.is_some_and(|selected| selected != *arch) {
                continue;
            }
            fields.collect_unknown(
                &format!("architecture.{}.", arch.as_str()),
                &mut unknown_fields,
            );
        }

        if let Some(license) = &manifest.license {
            license.collect_unknown("license.", &mut unknown_fields);
        }
        if let Some(module) = &manifest.psmodule {
            collect_extensions(&module.extensions, "psmodule.", &mut unknown_fields);
        }
        if let Some(update) = &manifest.autoupdate {
            update.collect_unknown("autoupdate.", &mut unknown_fields);
        }

        unknown_fields.sort_unstable();
        unknown_fields
    }

    fn validate(&self) -> Result<(), Error> {
        let manifest = &self.manifest;
        if manifest.version.trim().is_empty() {
            return Err(Error::EmptyVersion);
        }
        if schema::has_invalid_tolerant_version_char(&manifest.version) {
            return Err(Error::InvalidField {
                field: "version".to_owned(),
                reason: "version must not contain control characters",
            });
        }
        if let Some(depends) = &manifest.depends {
            depends.validate("depends")?;
        }
        if let Some(license) = &manifest.license {
            license.validate("license")?;
        }
        if let Some(persist) = &manifest.persist {
            persist.validate("persist", 2)?;
        }
        if let Some(suggestions) = &manifest.suggest {
            for (name, values) in suggestions {
                values.validate(&format!("suggest.{name}"))?;
            }
        }
        manifest.installation.validate("")?;
        for (arch, downloads) in &manifest.architecture {
            downloads.validate(&format!("architecture.{}.", arch.as_str()))?;
        }
        if let Some(update) = &manifest.autoupdate {
            update.validate("autoupdate.")?;
        }
        Ok(())
    }
}
