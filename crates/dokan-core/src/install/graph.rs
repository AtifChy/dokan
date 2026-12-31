//! Operation-local dependency binding and outcomes, separate from transfer and activation.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
};

use super::{
    InstallError, InstallRecipe, InstallStore, InstalledPackage, PackageInstallResult,
    engine::Source,
};
use crate::{
    Architecture, CancellationToken, LocalRepository, PackageId, PackageSpec, ResolutionLimits,
};

/// Sources are explicit. Captured manifests are moved without reopening their contents.
#[derive(Debug)]
pub enum InstallRequest {
    Package(PackageSpec),
    Manifest(PathBuf),
    Captured(Box<InstallRecipe>),
    Historical(Box<crate::HistoricalManifest>),
}

#[derive(Debug)]
pub enum InstallPackageOutcome {
    Installed(Box<InstalledPackage>),
    Reused(Box<InstalledPackage>),
    Failed(InstallError),
    Blocked(InstallError),
}

impl InstallPackageOutcome {
    /// Only committed or revalidated installed generations satisfy dependents.
    pub fn package(&self) -> Option<&InstalledPackage> {
        match self {
            Self::Installed(p) | Self::Reused(p) => Some(p),
            _ => None,
        }
    }
    /// Preserve the typed cause for failures and blocked packages.
    pub fn error(&self) -> Option<&InstallError> {
        match self {
            Self::Failed(e) | Self::Blocked(e) => Some(e),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct InstallPackageResult {
    pub name: String,
    pub bucket: Option<String>,
    pub manifest: PathBuf,
    pub outcome: InstallPackageOutcome,
}

/// Successful request entries index packages in dependency-first order.
/// A package entry can still have a failed or blocked outcome.
#[derive(Debug)]
pub struct InstallBatchReport {
    pub requests: Vec<Result<usize, InstallError>>,
    pub packages: Vec<InstallPackageResult>,
}

impl InstallBatchReport {
    /// Count requested failures independently of automatically installed dependencies.
    pub fn failed_requests(&self) -> usize {
        self.requests
            .iter()
            .filter(|r| match r {
                Ok(index) => self
                    .packages
                    .get(*index)
                    .is_none_or(|p| p.outcome.package().is_none()),
                Err(_) => true,
            })
            .count()
    }
    /// Reused generations are never counted as new installations.
    pub fn installed_count(&self) -> usize {
        self.packages
            .iter()
            .filter(|p| matches!(p.outcome, InstallPackageOutcome::Installed(_)))
            .count()
    }
    /// Count each reused dependency once, even when several roots need it.
    pub fn reused_count(&self) -> usize {
        self.packages
            .iter()
            .filter(|p| matches!(p.outcome, InstallPackageOutcome::Reused(_)))
            .count()
    }
}

pub(super) struct Metadata {
    pub name: String,
    pub bucket: Option<String>,
    pub path: PathBuf,
    pub dependencies: Vec<usize>,
    pub architecture: Architecture,
    pub reused: bool,
}

pub(super) struct ExecutionGraph {
    pub metadata: Vec<Metadata>,
    pub requests: Vec<Result<usize, InstallError>>,
    pub reused: Vec<Option<InstalledPackage>>,
    pub replacements: Vec<Option<InstalledPackage>>,
    pub errors: Vec<Option<InstallError>>,
    pub update: Option<super::update::UpdateMetadata>,
    pub independent: bool,
}

impl ExecutionGraph {
    /// Keep final installation counts distinct from reused generations after their owners move out.
    pub fn is_reused(&self, index: usize) -> bool {
        self.metadata[index].reused
    }

    /// Find live closures only after all prerequisites of each root are ready.
    pub fn needed(&self, failed: &[bool]) -> Vec<bool> {
        let mut needed = vec![false; self.metadata.len()];
        for root in self.requests.iter().filter_map(|r| r.as_ref().ok()) {
            let mut closure = vec![false; needed.len()];
            let mut pending = vec![*root];
            let mut ready = true;
            while let Some(index) = pending.pop() {
                if closure[index] {
                    continue;
                }
                if failed[index] {
                    ready = false;
                    break;
                }
                closure[index] = true;
                pending.extend(&self.metadata[index].dependencies);
            }
            if ready {
                for (needed, member) in needed.iter_mut().zip(closure) {
                    *needed |= member;
                }
            }
        }
        needed
    }

    /// Name the immediate prerequisite that blocked a node, or its failed requesting root.
    pub fn blocker(&self, index: usize, failed: &[bool]) -> String {
        self.metadata[index]
            .dependencies
            .iter()
            .find(|&&i| failed[i])
            .map(|&i| self.metadata[i].name.clone())
            .or_else(|| {
                self.requests
                    .iter()
                    .filter_map(|r| r.as_ref().ok())
                    .find(|&&i| failed[i] && self.contains(i, index))
                    .map(|&i| self.metadata[i].name.clone())
            })
            .unwrap_or_else(|| "requested package".to_owned())
    }

    /// Associate skipped prerequisites with an actual requesting closure rather than another failed root.
    fn contains(&self, root: usize, target: usize) -> bool {
        let mut seen = vec![false; self.metadata.len()];
        let mut pending = vec![root];
        while let Some(index) = pending.pop() {
            if index == target {
                return true;
            }
            if !seen[index] {
                seen[index] = true;
                pending.extend(&self.metadata[index].dependencies);
            }
        }
        false
    }

    /// Move settled worker results into the public graph report without cloning captures.
    pub fn report(self, results: Vec<PackageInstallResult>) -> InstallBatchReport {
        let packages = self
            .metadata
            .into_iter()
            .zip(results)
            .map(|(meta, result)| {
                let outcome = match result.result {
                    Ok(package) if meta.reused => InstallPackageOutcome::Reused(Box::new(package)),
                    Ok(package) => InstallPackageOutcome::Installed(Box::new(package)),
                    Err(error @ InstallError::Blocked { .. }) => {
                        InstallPackageOutcome::Blocked(error)
                    }
                    Err(error) => InstallPackageOutcome::Failed(error),
                };
                InstallPackageResult {
                    name: meta.name,
                    bucket: meta.bucket,
                    manifest: meta.path,
                    outcome,
                }
            })
            .collect();
        InstallBatchReport {
            requests: self.requests,
            packages,
        }
    }
}

struct Node {
    name: String,
    bucket: Option<String>,
    revision: Option<String>,
    path: PathBuf,
    manifest: Option<crate::LoadedManifest>,
    reused: Option<InstalledPackage>,
    replacement: Option<InstalledPackage>,
    error: Option<InstallError>,
    dependencies: Vec<usize>,
}

struct Builder<'a> {
    repository: LocalRepository,
    installed: HashMap<String, InstalledPackage>,
    nodes: Vec<Node>,
    identities: HashMap<(Option<String>, String, PathBuf), usize>,
    lookups: HashMap<PackageSpec, usize>,
    catalogs: HashMap<String, Vec<crate::repository::PackageLocation>>,
    limit: usize,
    edges: usize,
    architecture: Architecture,
    cancel: &'a CancellationToken,
}

impl Builder<'_> {
    /// Bind repository lookup through the existing source priority and discovery cache.
    fn package(&mut self, request: &PackageSpec) -> Result<usize, InstallError> {
        if let Some(&index) = self.lookups.get(request) {
            return Ok(index);
        }
        let location = self
            .repository
            .locate(request, &mut self.catalogs)
            .map_err(|e| InstallError::Manifest(Box::new(e)))?;
        let index = self.insert(
            location.id.name().to_owned(),
            Some(location.id.bucket().to_owned()),
            location.path,
            None,
        )?;
        self.lookups.insert(request.clone(), index);
        Ok(index)
    }

    /// Deduplicate source identities before loading a manifest or retaining an installed generation.
    fn insert(
        &mut self,
        name: String,
        bucket: Option<String>,
        path: PathBuf,
        manifest: Option<crate::LoadedManifest>,
    ) -> Result<usize, InstallError> {
        self.insert_with_revision(name, bucket, path, manifest, None, false)
    }

    /// Insert a normal or historical manifest node, detecting conflicting versions in one batch.
    fn insert_with_revision(
        &mut self,
        name: String,
        bucket: Option<String>,
        path: PathBuf,
        manifest: Option<crate::LoadedManifest>,
        revision: Option<String>,
        allow_replace: bool,
    ) -> Result<usize, InstallError> {
        if self.cancel.is_cancelled() {
            return Err(InstallError::Cancelled);
        }
        let name = name.to_ascii_lowercase();
        if !crate::package::valid_component(&name) {
            return Err(super::StateError::Name { name }.into());
        }
        let bucket = bucket.map(|b| b.to_ascii_lowercase());
        if let Some(bucket) = &bucket
            && !crate::package::valid_component(bucket)
        {
            return Err(InstallError::Manifest(Box::new(
                crate::Error::InvalidBucketName {
                    name: bucket.clone(),
                },
            )));
        }
        let key = (
            bucket.clone(),
            name.clone(),
            if bucket.is_some() {
                PathBuf::new()
            } else {
                path.clone()
            },
        );
        if let Some(&existing_index) = self.identities.get(&key) {
            let existing = &self.nodes[existing_index];
            let version_conflict = existing.revision != revision
                || existing
                    .manifest
                    .as_ref()
                    .zip(manifest.as_ref())
                    .is_some_and(|(a, b)| a.manifest().version != b.manifest().version);
            if version_conflict {
                self.nodes[existing_index].error =
                    Some(InstallError::Duplicate { name: name.clone() });
                return Err(InstallError::Duplicate { name });
            }
            return Ok(existing_index);
        }
        if self.nodes.len() >= self.limit {
            return Err(InstallError::Manifest(Box::new(
                crate::Error::ResolutionLimit {
                    resource: "packages",
                    limit: self.limit,
                },
            )));
        }
        let mut error = None;
        let mut replacement = None;
        let reused = if allow_replace {
            if let Some(package) = self.installed.get(&name) {
                let record = &package.record;
                let source_matches = record.bucket.as_ref() == bucket.as_ref() && bucket.is_some();
                let requested_version = manifest
                    .as_ref()
                    .map(|loaded| loaded.manifest().version.as_str());
                if requested_version == Some(record.version.as_str()) {
                    return Err(super::StateError::AlreadyInstalled { name }.into());
                } else if record.held {
                    return Err(super::StateError::Held { name }.into());
                } else if !source_matches || record.architecture != self.architecture {
                    error = Some(InstallError::DependencyMismatch { name: name.clone() });
                } else {
                    replacement = Some(package.clone());
                }
            }
            None
        } else {
            self.installed.get(&name).and_then(|package| {
                let record = &package.record;
                let source_matches = record.bucket.as_ref() == bucket.as_ref() && bucket.is_some()
                    || record.bucket.is_none() && record.source_manifest == path;
                if !source_matches || record.architecture != self.architecture {
                    error = Some(InstallError::DependencyMismatch { name: name.clone() });
                    None
                } else {
                    Some(package.clone())
                }
            })
        };
        let manifest = if error.is_none() && reused.is_none() {
            match manifest.map_or_else(|| crate::LoadedManifest::from_named_path(&name, &path), Ok)
            {
                Ok(manifest) => Some(manifest.with_name(name.clone())),
                Err(e) => {
                    error = Some(InstallError::Manifest(Box::new(e)));
                    None
                }
            }
        } else {
            None
        };
        let index = self.nodes.len();
        self.identities.insert(key, index);
        self.nodes.push(Node {
            name,
            bucket,
            revision,
            path,
            manifest,
            reused,
            replacement,
            error,
            dependencies: Vec::new(),
        });
        Ok(index)
    }

    /// Reused generations follow their recorded edges without reading newer bucket recipes.
    fn retained(&mut self, id: &PackageId) -> Result<usize, InstallError> {
        let package =
            self.installed
                .get(id.name())
                .ok_or_else(|| super::StateError::DependencyChanged {
                    name: id.to_string(),
                })?;
        let path = package.record.source_manifest.clone();
        let matches = match package.record.bucket.as_deref() {
            Some(bucket) => bucket == id.bucket(),
            None => {
                let request = id
                    .to_string()
                    .parse()
                    .map_err(|e| InstallError::Manifest(Box::new(e)))?;
                self.repository
                    .locate(&request, &mut self.catalogs)
                    .map_err(|e| InstallError::Manifest(Box::new(e)))?
                    .path
                    == path
            }
        };
        if !matches {
            return Err(InstallError::DependencyMismatch {
                name: id.to_string(),
            });
        }
        self.insert(
            id.name().to_owned(),
            Some(id.bucket().to_owned()),
            path,
            None,
        )
    }

    /// Expand with an explicit queue so graph depth cannot grow the call stack.
    fn expand(&mut self, roots: &[Result<usize, InstallError>]) -> Result<(), InstallError> {
        let mut pending: VecDeque<_> = roots
            .iter()
            .filter_map(|r| r.as_ref().ok().copied())
            .collect();
        let mut expanded = HashSet::new();
        while let Some(index) = pending.pop_front() {
            if !expanded.insert(index) {
                continue;
            }
            if self.cancel.is_cancelled() {
                return Err(InstallError::Cancelled);
            }
            if self.nodes[index].error.is_none() {
                let edges = if let Some(package) = &self.nodes[index].reused {
                    package
                        .record
                        .dependencies
                        .iter()
                        .cloned()
                        .map(Edge::Retained)
                        .collect::<Vec<_>>()
                } else {
                    self.nodes[index]
                        .manifest
                        .as_ref()
                        .and_then(|m| m.manifest().depends.as_ref())
                        .map_or(&[][..], |d| d.as_slice())
                        .iter()
                        .map(|s| Edge::Request(s.clone()))
                        .collect()
                };
                for edge in edges {
                    self.edges += 1;
                    let child = if self.edges > ResolutionLimits::default().max_dependencies {
                        Err(InstallError::Manifest(Box::new(
                            crate::Error::ResolutionLimit {
                                resource: "dependencies",
                                limit: ResolutionLimits::default().max_dependencies,
                            },
                        )))
                    } else {
                        match edge {
                            Edge::Retained(id) => self.retained(&id),
                            Edge::Request(text) => text
                                .parse()
                                .map_err(|e| InstallError::Manifest(Box::new(e)))
                                .and_then(|spec| self.package(&spec)),
                        }
                    };
                    match child {
                        Ok(child) => {
                            if !self.nodes[index].dependencies.contains(&child) {
                                self.nodes[index].dependencies.push(child);
                                pending.push_back(child);
                            }
                        }
                        Err(e) => {
                            self.nodes[index].error = Some(e);
                            break;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

enum Edge {
    Request(String),
    Retained(PackageId),
}

/// Order a bounded graph iteratively and return every cycle member for independent failure reporting.
pub(super) fn dependency_order(
    edges: &[Vec<usize>],
    names: &[String],
) -> (Vec<usize>, Vec<(usize, Vec<String>)>) {
    let mut state = vec![0u8; edges.len()];
    let mut order = Vec::new();
    let mut cycles = Vec::new();
    for start in 0..edges.len() {
        if state[start] != 0 {
            continue;
        }
        let mut stack = vec![(start, 0)];
        state[start] = 1;
        while let Some((node, next)) = stack.last_mut() {
            if *next == edges[*node].len() {
                state[*node] = 2;
                order.push(*node);
                stack.pop();
                continue;
            }
            let child = edges[*node][*next];
            *next += 1;
            if state[child] == 0 {
                state[child] = 1;
                stack.push((child, 0));
            } else if state[child] == 1 {
                let offset = stack
                    .iter()
                    .position(|&(n, _)| n == child)
                    .expect("visiting node belongs to the active stack");
                let mut chain: Vec<_> = stack[offset..]
                    .iter()
                    .map(|&(n, _)| names[n].clone())
                    .collect();
                chain.push(names[child].clone());
                cycles.extend(stack[offset..].iter().map(|&(n, _)| (n, chain.clone())));
            }
        }
    }
    (order, cycles)
}

/// Resolve once on the blocking worker and keep every recipe owned through execution.
pub(super) fn resolve(
    store: &InstallStore,
    repository: LocalRepository,
    requests: Vec<InstallRequest>,
    architecture: Architecture,
    independent: bool,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<(Vec<Source>, ExecutionGraph), InstallError> {
    let installed = store
        .list()?
        .into_iter()
        .map(|p| (p.record.name.clone(), p))
        .collect();
    let mut builder = Builder {
        repository,
        installed,
        nodes: Vec::new(),
        identities: HashMap::new(),
        lookups: HashMap::new(),
        catalogs: HashMap::new(),
        limit,
        edges: 0,
        architecture,
        cancel,
    };
    let mut roots = Vec::new();
    for request in requests {
        let result = match request {
            InstallRequest::Package(spec) => builder.package(&spec),
            InstallRequest::Manifest(path) => path
                .canonicalize()
                .map_err(|e| super::fs::error("canonicalize source", &path, e).into())
                .and_then(|path| {
                    let manifest = crate::LoadedManifest::from_path(&path)
                        .map_err(|e| InstallError::Manifest(Box::new(e)))?;
                    builder.insert(manifest.name().to_owned(), None, path, Some(manifest))
                }),
            InstallRequest::Captured(recipe) => recipe
                .path
                .canonicalize()
                .map_err(|e| super::fs::error("canonicalize source", &recipe.path, e).into())
                .and_then(|path| {
                    builder.insert(
                        recipe.manifest.name().to_owned(),
                        recipe.bucket,
                        path,
                        Some(recipe.manifest),
                    )
                }),
            InstallRequest::Historical(historical) => historical
                .path
                .canonicalize()
                .map_err(|e| super::fs::error("canonicalize source", &historical.path, e).into())
                .and_then(|path| {
                    builder.insert_with_revision(
                        historical.manifest.name().to_owned(),
                        Some(historical.bucket),
                        path,
                        Some(historical.manifest),
                        Some(historical.revision),
                        true,
                    )
                }),
        };
        roots.push(result.and_then(|index| {
            if builder.nodes[index].replacement.is_none()
                && builder.installed.contains_key(&builder.nodes[index].name)
            {
                Err(super::StateError::AlreadyInstalled {
                    name: builder.nodes[index].name.clone(),
                }
                .into())
            } else {
                Ok(index)
            }
        }));
    }
    if !independent {
        builder.expand(&roots)?;
    }
    // Every conflicting identity is rejected, irrespective of root encounter order.
    let mut names: HashMap<String, usize> = HashMap::new();
    for index in 0..builder.nodes.len() {
        if let Some(&first) = names.get(&builder.nodes[index].name) {
            for node in [first, index] {
                builder.nodes[node].error = Some(InstallError::Manifest(Box::new(
                    crate::Error::PackageConflict {
                        name: builder.nodes[index].name.clone(),
                        first: builder.nodes[first].path.display().to_string(),
                        second: builder.nodes[index].path.display().to_string(),
                    },
                )));
            }
        } else {
            names.insert(builder.nodes[index].name.clone(), index);
        }
    }
    let mut reachable = vec![false; builder.nodes.len()];
    let mut pending: Vec<_> = roots
        .iter()
        .filter_map(|r| r.as_ref().ok().copied())
        .collect();
    while let Some(index) = pending.pop() {
        if !reachable[index] {
            reachable[index] = true;
            pending.extend(&builder.nodes[index].dependencies);
        }
    }
    let mut states = vec![0u8; builder.nodes.len()];
    let mut order = Vec::new();
    for start in 0..builder.nodes.len() {
        if states[start] != 0 || !reachable[start] {
            continue;
        }
        let mut stack = vec![(start, 0)];
        states[start] = 1;
        while let Some((node, next)) = stack.last_mut() {
            if *next == builder.nodes[*node].dependencies.len() {
                states[*node] = 2;
                order.push(*node);
                stack.pop();
                continue;
            }
            let child = builder.nodes[*node].dependencies[*next];
            *next += 1;
            match states[child] {
                0 => {
                    states[child] = 1;
                    stack.push((child, 0));
                }
                1 => {
                    let offset = stack
                        .iter()
                        .position(|&(n, _)| n == child)
                        .expect("active child is on stack");
                    let mut cycle: Vec<_> = stack[offset..]
                        .iter()
                        .map(|&(n, _)| builder.nodes[n].name.clone())
                        .collect();
                    cycle.push(builder.nodes[child].name.clone());
                    for &(n, _) in &stack[offset..] {
                        builder.nodes[n].error = Some(InstallError::Manifest(Box::new(
                            crate::Error::DependencyCycle {
                                cycle: cycle.clone(),
                            },
                        )));
                    }
                }
                _ => (),
            }
        }
    }
    let mut remap = vec![0; builder.nodes.len()];
    for (new, &old) in order.iter().enumerate() {
        remap[old] = new;
    }
    let mut nodes: Vec<_> = builder.nodes.into_iter().map(Some).collect();
    let mut sources = Vec::new();
    let mut graph = ExecutionGraph {
        metadata: Vec::new(),
        requests: roots.into_iter().map(|r| r.map(|i| remap[i])).collect(),
        reused: Vec::new(),
        replacements: Vec::new(),
        errors: Vec::new(),
        update: None,
        independent,
    };
    for index in order {
        let node = nodes[index].take().expect("each graph node occurs once");
        sources.push(match node.manifest {
            Some(manifest) => Source::Loaded(
                node.path.clone(),
                Box::new(manifest),
                node.bucket.clone(),
                node.revision.clone(),
            ),
            None => Source::Unavailable(node.path.clone()),
        });
        graph.metadata.push(Metadata {
            name: node.name,
            bucket: node.bucket,
            path: node.path,
            dependencies: node.dependencies.into_iter().map(|i| remap[i]).collect(),
            reused: node.reused.is_some(),
            architecture,
        });
        graph.reused.push(node.reused);
        graph.replacements.push(node.replacement);
        graph.errors.push(node.error);
    }
    Ok((sources, graph))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_graph(edges: &[&[usize]], names: &[&str], roots: &[usize]) -> ExecutionGraph {
        ExecutionGraph {
            metadata: names
                .iter()
                .zip(edges)
                .map(|(&name, &deps)| Metadata {
                    name: name.to_owned(),
                    bucket: Some("main".to_owned()),
                    path: PathBuf::from(format!("{name}.json")),
                    dependencies: deps.to_vec(),
                    architecture: Architecture::X64,
                    reused: false,
                })
                .collect(),
            requests: roots.iter().map(|&r| Ok(r)).collect(),
            reused: std::iter::repeat_with(|| None).take(names.len()).collect(),
            replacements: std::iter::repeat_with(|| None).take(names.len()).collect(),
            errors: std::iter::repeat_with(|| None).take(names.len()).collect(),
            update: None,
            independent: false,
        }
    }

    fn naive_needed(graph: &ExecutionGraph, failed: &[bool]) -> Vec<bool> {
        let mut needed = vec![false; graph.metadata.len()];
        for root in graph.requests.iter().filter_map(|r| r.as_ref().ok()) {
            let mut closure = vec![false; needed.len()];
            let mut pending = vec![*root];
            let mut ready = true;
            while let Some(index) = pending.pop() {
                if closure[index] {
                    continue;
                }
                closure[index] = true;
                ready &= !failed[index];
                pending.extend(&graph.metadata[index].dependencies);
            }
            if ready {
                for (needed, member) in needed.iter_mut().zip(closure) {
                    *needed |= member;
                }
            }
        }
        needed
    }

    #[test]
    fn needed_matches_full_closure_across_diamonds_and_partial_failures() {
        // 0: leaf_ok, 1: leaf_bad, 2: mid_a(0,1), 3: mid_b(0), 4: root_a(2,3), 5: root_b(3)
        let graph = test_graph(
            &[&[], &[], &[0, 1], &[0], &[2, 3], &[3]],
            &["leaf_ok", "leaf_bad", "mid_a", "mid_b", "root_a", "root_b"],
            &[4, 5],
        );
        for mask in 0..(1usize << 6) {
            let failed: Vec<bool> = (0..6).map(|bit| (mask & (1 << bit)) != 0).collect();
            assert_eq!(
                graph.needed(&failed),
                naive_needed(&graph, &failed),
                "mask {mask:06b}"
            );
        }
        let mut failed = vec![false; 6];
        failed[1] = true;
        assert_eq!(
            graph.needed(&failed),
            vec![true, false, false, true, false, true]
        );
        assert_eq!(graph.blocker(2, &failed), "leaf_bad");
        failed[4] = true;
        assert_eq!(graph.blocker(2, &failed), "leaf_bad");
        let failed_root = vec![false, false, false, false, true, false];
        assert_eq!(graph.blocker(2, &failed_root), "root_a");
        assert_eq!(
            graph.needed(&failed_root),
            vec![true, false, false, true, false, true]
        );
    }
}
