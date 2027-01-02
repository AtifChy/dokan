use std::collections::HashMap;

use serde::Serialize;

use crate::{
    Architecture, DownloadSource, Error, LoadedManifest,
    manifest::{InstallFields, StringList},
    verification::{ArtifactVerification, VerificationPolicy},
};

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct InstallPlan<'a> {
    pub schema_version: u32,
    pub name: &'a str,
    pub version: &'a str,
    pub architecture: Architecture,
    pub dependencies: &'a [String],
    pub downloads: Vec<ArtifactPlan<'a>>,
    pub extraction: ExtractionPlan<'a>,
    pub required_capabilities: Vec<RequiredCapability>,
    pub unknown_fields: Vec<String>,
}

/// Requirements of the selected recipe, including future uninstall behavior.
/// Absence of requirements does not imply that a recipe is safe to execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequiredCapability {
    Shims,
    Persistence,
    Environment,
    Shortcuts,
    PowerShellModule,
    InstallHooks,
    UninstallHooks,
    Installer,
    Uninstaller,
    InnoSetupExtraction,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ArtifactPlan<'a> {
    /// Original recipe text, retained for source identity and diagnostics.
    pub url: &'a str,
    /// Parsed request target and local filename; no fragments go to the server.
    pub source: DownloadSource,
    pub verification: ArtifactVerification,
}

/// List are indexed by extracted archive, not by URL. Plain files must not
/// consume a slot. Classification waits for resolved download filenames.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ExtractionPlan<'a> {
    pub extract_dir: &'a [String],
    pub extract_to: &'a [String],
    pub innosetup: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ArchiveExtraction<'a> {
    pub extract_dir: Option<&'a str>,
    pub extract_to: Option<&'a str>,
}

impl<'a> ExtractionPlan<'a> {
    /// Returns the extraction plan for a specific archive by index.
    pub fn for_archive(&self, index: usize) -> ArchiveExtraction<'a> {
        let at = |values: &'a [String]| {
            values
                .get(index)
                .map(String::as_str)
                .filter(|s| !s.is_empty())
        };
        ArchiveExtraction {
            extract_dir: at(self.extract_dir),
            extract_to: at(self.extract_to),
        }
    }
}

impl LoadedManifest {
    /// Resolves per-property overrides without filesystem, network, environment,
    /// or process access. Never silenty selects a different CPU architecture.
    pub fn plan(&self, architecture: Architecture) -> Result<InstallPlan<'_>, Error> {
        self.plan_with_policy(architecture, VerificationPolicy::default())
    }

    /// Build explicit verification requirements without reading external state.
    /// Skip only affects hash handling, never URL/filename/collision validation.
    pub fn plan_with_policy(
        &self,
        architecture: Architecture,
        policy: VerificationPolicy,
    ) -> Result<InstallPlan<'_>, Error> {
        let manifest = self.manifest();
        let root = &manifest.installation;

        let overrides = manifest.architecture.get(&architecture);
        let resolve =
            |select: fn(&InstallFields) -> Option<&StringList>| effective(root, overrides, select);

        let urls = values(resolve(|v| v.url.as_ref()));
        if urls.is_empty() {
            return Err(Error::NoDownloads { architecture });
        }

        let hashes = resolve(|v| v.hash.as_ref());
        let extract_dir = resolve(|v| v.extract_dir.as_ref());
        let extract_to = resolve(|v| v.extract_to.as_ref());

        let field = |name: &str| {
            let is_override = overrides.is_some_and(|v| match name {
                "url" => v.url.is_some(),
                "hash" => v.hash.is_some(),
                "extract_dir" => v.extract_dir.is_some(),
                "extract_to" => v.extract_to.is_some(),
                _ => false,
            });
            if is_override {
                format!("architecture.{}.{name}", architecture.as_str())
            } else {
                name.to_owned()
            }
        };

        if let Some(hashes) = hashes.filter(|_| policy.bypass_reason(&manifest.version).is_none())
            && hashes.as_slice().len() != urls.len()
        {
            return Err(Error::FieldCount {
                field: field("hash"),
                expected: urls.len(),
                actual: hashes.as_slice().len(),
            });
        }

        for (name, value) in [("extract_dir", extract_dir), ("extract_to", extract_to)] {
            // Exact archive count is unknown, but cannot exceed download count.
            if values(value).len() > urls.len() {
                return Err(Error::InvalidField {
                    field: field(name),
                    reason: "extraction slots cannot outnumber downloads",
                });
            }
        }

        let hashes = values(hashes);
        let mut filenames = HashMap::with_capacity(urls.len());
        let mut unicode_filenames: Vec<(String, usize)> = Vec::new();
        let downloads = urls
            .iter()
            .enumerate()
            .map(|(index, url)| {
                let source =
                    DownloadSource::parse(url).map_err(|source| Error::InvalidDownload {
                        field: field("url"),
                        index,
                        source,
                    })?;
                let name = source.filename();
                let conflict = if name.is_ascii() {
                    filenames.insert(name.to_ascii_lowercase(), index)
                } else {
                    let existing = unicode_filenames
                        .iter()
                        .find(|(previous, _)| crate::fs_checks::ordinal_eq(previous, name))
                        .map(|(_, first)| *first);
                    if existing.is_none() {
                        unicode_filenames.push((name.to_owned(), index));
                    }
                    existing
                };
                if let Some(first) = conflict {
                    return Err(Error::DownloadFilenameConflict {
                        field: field("url"),
                        filename: name.to_owned(),
                        first,
                        second: index,
                    });
                }

                let verification = policy
                    .for_artifact(&manifest.version, hashes.get(index).map(String::as_str))
                    .map_err(|source| Error::InvalidDigest {
                        field: field("hash"),
                        index,
                        source,
                    })?;

                Ok(ArtifactPlan {
                    url,
                    source,
                    verification,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let innosetup = overrides
            .and_then(|v| v.innosetup)
            .or(root.innosetup)
            .unwrap_or(false);

        // Presence is conservative: scripts and arguments remain literal data.
        // Each Option falls back as a whole, including installer objects/maps.
        let requirements = [
            (
                RequiredCapability::Shims,
                effective(root, overrides, |v| v.bin.as_ref()).is_some(),
            ),
            (RequiredCapability::Persistence, manifest.persist.is_some()),
            (
                RequiredCapability::Environment,
                resolve(|v| v.env_add_path.as_ref()).is_some()
                    || effective(root, overrides, |v| v.env_set.as_ref()).is_some(),
            ),
            (
                RequiredCapability::Shortcuts,
                effective(root, overrides, |v| v.shortcuts.as_ref()).is_some(),
            ),
            (
                RequiredCapability::PowerShellModule,
                manifest.psmodule.is_some(),
            ),
            (
                RequiredCapability::InstallHooks,
                resolve(|v| v.pre_install.as_ref()).is_some()
                    || resolve(|v| v.post_install.as_ref()).is_some(),
            ),
            (
                RequiredCapability::UninstallHooks,
                resolve(|v| v.pre_uninstall.as_ref()).is_some()
                    || resolve(|v| v.post_uninstall.as_ref()).is_some(),
            ),
            (
                RequiredCapability::Installer,
                effective(root, overrides, |v| v.installer.as_ref()).is_some(),
            ),
            (
                RequiredCapability::Uninstaller,
                effective(root, overrides, |v| v.uninstaller.as_ref()).is_some(),
            ),
            (RequiredCapability::InnoSetupExtraction, innosetup),
        ];
        let required_capabilities = requirements
            .into_iter()
            .filter_map(|(cap, req)| req.then_some(cap))
            .collect();

        Ok(InstallPlan {
            schema_version: 1,
            name: self.name(),
            version: &manifest.version,
            architecture,
            dependencies: values(manifest.depends.as_ref()),
            downloads,
            extraction: ExtractionPlan {
                extract_dir: values(extract_dir),
                extract_to: values(extract_to),
                innosetup,
            },
            required_capabilities,
            unknown_fields: self.unknown_fields(Some(architecture)),
        })
    }
}

fn effective<'a, T>(
    root: &'a InstallFields,
    overrides: Option<&'a InstallFields>,
    select: impl Fn(&'a InstallFields) -> Option<&'a T>,
) -> Option<&'a T> {
    overrides.and_then(&select).or_else(|| select(root))
}

fn values(value: Option<&StringList>) -> &[String] {
    value.map_or(&[], StringList::as_slice)
}
