//! Update candidates follow installed provenance, while new dependencies use repository priority.
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
};

use super::{UpdateMetadata, UpdateOptions, UpdateRequest, UpdateSkipReason};
use crate::{
    Architecture, CancellationToken, LoadedManifest, LocalRepository, PackageSpec,
    install::{
        InstallError, InstallStore, InstalledPackage,
        engine::Source,
        graph::{ExecutionGraph, Metadata},
    },
};

struct Node {
    name: String,
    bucket: Option<String>,
    path: PathBuf,
    architecture: Architecture,
    old: Option<InstalledPackage>,
    manifest: Option<LoadedManifest>,
    skip: Option<UpdateSkipReason>,
    error: Option<InstallError>,
    edges: Vec<usize>,
}

struct Builder<'a> {
    repository: LocalRepository,
    installed: HashMap<String, InstalledPackage>,
    nodes: Vec<Node>,
    names: HashMap<String, usize>,
    roots: HashSet<String>,
    options: UpdateOptions,
    edge_count: usize,
    cancel: &'a CancellationToken,
    catalogs: HashMap<String, Vec<crate::repository::PackageLocation>>,
}

impl Builder<'_> {
    /// Resolve installed names at their saved source and enforce inherited dependency architecture.
    fn bind(
        &mut self,
        request: &PackageSpec,
        inherited: Option<Architecture>,
    ) -> Result<usize, InstallError> {
        if self.cancel.is_cancelled() {
            return Err(InstallError::Cancelled);
        }
        let old = self.installed.get(request.name()).cloned();
        if let Some(old) = &old
            && (inherited.is_some_and(|arch| arch != old.record.architecture)
                || request.bucket().is_some_and(|bucket| {
                    old.record
                        .bucket
                        .as_deref()
                        .is_some_and(|saved| saved != bucket)
                }))
        {
            if let Some(&index) = self.names.get(request.name()) {
                self.nodes[index].error = Some(InstallError::DependencyMismatch {
                    name: request.to_string(),
                });
                return Ok(index);
            }
            // Bind the installed identity before recording the conflict so every sharing closure fails.
            let canonical: PackageSpec = request.name().parse().map_err(manifest_error)?;
            let index = self.bind(&canonical, None)?;
            self.nodes[index].error = Some(InstallError::DependencyMismatch {
                name: request.to_string(),
            });
            return Ok(index);
        }
        if let Some(old) = &old
            && old.record.held
        {
            if inherited.is_some_and(|arch| arch != old.record.architecture)
                || request
                    .bucket()
                    .is_some_and(|bucket| old.record.bucket.as_deref() != Some(bucket))
            {
                let index = self.nodes.len();
                self.names.insert(request.name().to_owned(), index);
                self.nodes.push(Node {
                    name: request.name().to_owned(),
                    bucket: old.record.bucket.clone(),
                    path: old.record.source_manifest.clone(),
                    architecture: old.record.architecture,
                    old: Some(old.clone()),
                    manifest: None,
                    skip: None,
                    error: Some(InstallError::DependencyMismatch {
                        name: request.to_string(),
                    }),
                    edges: Vec::new(),
                });
                return Ok(index);
            }
            let index = self.nodes.len();
            self.names.insert(request.name().to_owned(), index);
            self.nodes.push(Node {
                name: request.name().to_owned(),
                bucket: old.record.bucket.clone(),
                path: old.record.source_manifest.clone(),
                architecture: old.record.architecture,
                old: Some(old.clone()),
                manifest: None,
                skip: Some(UpdateSkipReason::Held),
                error: None,
                edges: Vec::new(),
            });
            return Ok(index);
        }
        if let Some(&index) = self.names.get(request.name()) {
            if old.is_none() {
                match self.repository.locate(request, &mut self.catalogs) {
                    Ok(location)
                        if Some(location.id.bucket()) == self.nodes[index].bucket.as_deref() => {}
                    Ok(_) => {
                        self.nodes[index].error = Some(InstallError::DependencyMismatch {
                            name: request.to_string(),
                        })
                    }
                    Err(error) => self.nodes[index].error = Some(manifest_error(error)),
                }
            }
            if self.nodes[index].bucket.is_none()
                && (inherited.is_some() || request.bucket().is_some())
            {
                match self.repository.load(request).map_err(manifest_error) {
                    Ok(package) if package.path() == self.nodes[index].path => {
                        self.nodes[index].bucket = Some(package.id().bucket().to_owned())
                    }
                    _ => {
                        self.nodes[index].error = Some(InstallError::DependencyMismatch {
                            name: request.to_string(),
                        })
                    }
                }
            }
            let existing = &self.nodes[index];
            if request
                .bucket()
                .is_some_and(|b| existing.bucket.as_deref().is_some_and(|saved| b != saved))
                || inherited.is_some_and(|arch| arch != existing.architecture)
            {
                self.nodes[index].error = Some(InstallError::DependencyMismatch {
                    name: request.to_string(),
                });
            }
            return Ok(index);
        }
        if self.nodes.len() >= self.options.limits.max_packages {
            return Err(manifest_error(crate::Error::ResolutionLimit {
                resource: "packages",
                limit: self.options.limits.max_packages,
            }));
        }
        let architecture = old
            .as_ref()
            .map(|p| p.record.architecture)
            .or(inherited)
            .ok_or(InstallError::InputState(
                "new update root has no installed architecture",
            ))?;
        let mut bucket = old
            .as_ref()
            .and_then(|p| p.record.bucket.clone())
            .or_else(|| request.bucket().map(str::to_owned));
        let loaded = (|| {
            if let Some(old) = &old
                && old.record.bucket.is_none()
            {
                if inherited.is_some() || request.bucket().is_some() {
                    let package = self.repository.load(request).map_err(manifest_error)?;
                    if package.path() != old.record.source_manifest {
                        return Err(InstallError::DependencyMismatch {
                            name: request.to_string(),
                        });
                    }
                    let (id, path, manifest) = package.into_parts();
                    bucket = Some(id.bucket().to_owned());
                    return Ok((path, manifest));
                }
                let path = old.record.source_manifest.clone();
                return LoadedManifest::from_named_path(request.name(), &path)
                    .map(|manifest| (path, manifest))
                    .map_err(manifest_error);
            }
            let spec = if let Some(bucket) = &bucket {
                format!("{bucket}/{}", request.name())
                    .parse()
                    .map_err(manifest_error)?
            } else {
                request.clone()
            };
            let (id, path, manifest) = self
                .repository
                .load(&spec)
                .map_err(manifest_error)?
                .into_parts();
            bucket = Some(id.bucket().to_owned());
            Ok((path, manifest))
        })();
        let mut error = None;
        let mut skip = None;
        let (path, manifest) = match loaded {
            Ok((path, manifest)) => {
                if let Some(old) = &old {
                    let before = &old.record.version;
                    let after = &manifest.manifest().version;
                    let forced = self.options.force && self.roots.contains(request.name());
                    if before.eq_ignore_ascii_case("nightly")
                        != after.eq_ignore_ascii_case("nightly")
                    {
                        error = Some(InstallError::Unsupported {
                            reason: "stable/nightly channel transitions are not supported",
                        });
                    } else if !before.eq_ignore_ascii_case("nightly") {
                        match crate::compare_versions(before, after) {
                            Ok(Ordering::Less) if forced => {
                                error = Some(InstallError::Downgrade {
                                    name: request.name().to_owned(),
                                    installed: before.clone(),
                                    candidate: after.clone(),
                                })
                            }
                            Ok(Ordering::Less) => skip = Some(UpdateSkipReason::InstalledNewer),
                            Ok(Ordering::Equal) if !forced => {
                                skip = Some(UpdateSkipReason::Equivalent)
                            }
                            Ok(_) => (),
                            Err(source) => {
                                error = Some(InstallError::Version {
                                    name: request.name().to_owned(),
                                    source,
                                })
                            }
                        }
                    }
                }
                (path, Some(manifest))
            }
            Err(e) => {
                error = Some(e);
                (
                    old.as_ref()
                        .map(|p| p.record.source_manifest.clone())
                        .unwrap_or_default(),
                    None,
                )
            }
        };
        let index = self.nodes.len();
        self.names.insert(request.name().to_owned(), index);
        self.nodes.push(Node {
            name: request.name().to_owned(),
            bucket,
            path,
            architecture,
            old,
            manifest,
            skip,
            error,
            edges: Vec::new(),
        });
        Ok(index)
    }

    /// Expand each selected version's edges once, keeping unchanged nodes on retained dependency metadata.
    fn expand(&mut self, roots: &[Result<usize, InstallError>]) -> Result<(), InstallError> {
        let mut queue: VecDeque<_> = roots
            .iter()
            .filter_map(|r| r.as_ref().ok().copied())
            .collect();
        let mut visited = HashSet::new();
        while let Some(index) = queue.pop_front() {
            if !visited.insert(index) || self.nodes[index].error.is_some() {
                continue;
            }
            if self.cancel.is_cancelled() {
                return Err(InstallError::Cancelled);
            }
            let requests: Vec<_> = if self.nodes[index].skip.is_some() {
                self.nodes[index]
                    .old
                    .as_ref()
                    .ok_or(InstallError::InputState(
                        "unchanged update node has no installed generation",
                    ))?
                    .record
                    .dependencies
                    .iter()
                    .map(ToString::to_string)
                    .collect()
            } else {
                self.nodes[index]
                    .manifest
                    .as_ref()
                    .and_then(|m| m.manifest().depends.as_ref())
                    .map_or(&[][..], |d| d.as_slice())
                    .to_vec()
            };
            for request in requests {
                self.edge_count += 1;
                let child = if self.edge_count > self.options.limits.max_dependencies {
                    Err(manifest_error(crate::Error::ResolutionLimit {
                        resource: "dependencies",
                        limit: self.options.limits.max_dependencies,
                    }))
                } else {
                    request
                        .parse()
                        .map_err(manifest_error)
                        .and_then(|spec| self.bind(&spec, Some(self.nodes[index].architecture)))
                };
                match child {
                    Ok(child) => {
                        if !self.nodes[index].edges.contains(&child) {
                            self.nodes[index].edges.push(child);
                            queue.push_back(child);
                        }
                    }
                    Err(error) => {
                        self.nodes[index].error = Some(error);
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Preserve structured repository causes in the shared portable operation error type.
fn manifest_error(error: crate::Error) -> InstallError {
    InstallError::Manifest(Box::new(error))
}

/// Bind all roots before dependency traversal so force applies only to explicitly requested packages.
pub(super) fn resolve(
    root: &InstallStore,
    repository: LocalRepository,
    requests: Vec<UpdateRequest>,
    options: UpdateOptions,
    cancel: &CancellationToken,
) -> Result<(Vec<Source>, ExecutionGraph), InstallError> {
    if requests.iter().any(|r| matches!(r, UpdateRequest::All)) && requests.len() != 1 {
        return Err(InstallError::Options {
            reason: "all packages cannot be combined with named update requests",
        });
    }
    let installed = root.list()?;
    let specs = if requests.iter().any(|r| matches!(r, UpdateRequest::All)) {
        installed
            .iter()
            .map(|p| p.record.name.parse().map_err(manifest_error))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        requests
            .into_iter()
            .map(|r| match r {
                UpdateRequest::Package(spec) => spec,
                UpdateRequest::All => unreachable!(),
            })
            .collect()
    };
    let roots = specs
        .iter()
        .map(|r: &PackageSpec| r.name().to_owned())
        .collect();
    let mut builder = Builder {
        repository,
        installed: installed
            .into_iter()
            .map(|p| (p.record.name.clone(), p))
            .collect(),
        nodes: Vec::new(),
        names: HashMap::new(),
        roots,
        options,
        edge_count: 0,
        cancel,
        catalogs: HashMap::new(),
    };
    let mut requests = Vec::new();
    for spec in specs {
        requests.push(if !builder.installed.contains_key(spec.name()) {
            Err(super::super::StateError::NotInstalled {
                name: spec.name().to_owned(),
            }
            .into())
        } else {
            builder.bind(&spec, None)
        });
    }
    builder.expand(&requests)?;
    let edges: Vec<_> = builder.nodes.iter().map(|n| n.edges.clone()).collect();
    let names: Vec<_> = builder.nodes.iter().map(|n| n.name.clone()).collect();
    let (order, cycles) = super::super::graph::dependency_order(&edges, &names);
    for (index, cycle) in cycles {
        builder.nodes[index].error = Some(manifest_error(crate::Error::DependencyCycle { cycle }));
    }
    let mut remap = vec![0; order.len()];
    for (new, &old) in order.iter().enumerate() {
        remap[old] = new;
    }
    let mut nodes: Vec<_> = builder.nodes.into_iter().map(Some).collect();
    let mut sources = Vec::new();
    let mut update = UpdateMetadata {
        limit: options.limits.max_packages,
        previous: Vec::new(),
        skip: Vec::new(),
        replacements: Vec::new(),
    };
    let mut graph = ExecutionGraph {
        metadata: Vec::new(),
        requests: requests.into_iter().map(|r| r.map(|i| remap[i])).collect(),
        reused: Vec::new(),
        errors: Vec::new(),
        update: None,
    };
    for index in order {
        let node = nodes[index].take().ok_or(InstallError::InputState(
            "update order contains a duplicate node",
        ))?;
        update
            .previous
            .push(node.old.as_ref().map(|p| p.record.version.clone()));
        update.skip.push(node.skip);
        sources.push(
            if let Some(manifest) = node.manifest.filter(|_| node.skip.is_none()) {
                Source::Loaded(node.path.clone(), Box::new(manifest), node.bucket.clone())
            } else {
                Source::Unavailable(node.path.clone())
            },
        );
        graph.metadata.push(Metadata {
            name: node.name,
            bucket: node.bucket,
            path: node.path,
            architecture: node.architecture,
            dependencies: node.edges.into_iter().map(|i| remap[i]).collect(),
            reused: node.skip.is_some(),
        });
        graph.errors.push(node.error);
        if node.skip.is_some() {
            graph.reused.push(node.old);
            update.replacements.push(None);
        } else {
            graph.reused.push(None);
            update.replacements.push(node.old);
        }
    }
    graph.update = Some(update);
    Ok((sources, graph))
}
