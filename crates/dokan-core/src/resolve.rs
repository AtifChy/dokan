use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use crate::{
    Architecture, Error, InstallPlan, LocalRepository, PackageId, PackageSpec, ResolvedPackage,
    VerificationPolicy,
};

#[derive(Debug, Clone, Copy)]
pub struct ResolutionLimits {
    pub max_packages: usize,
    pub max_dependencies: usize,
}

impl Default for ResolutionLimits {
    fn default() -> Self {
        Self {
            max_packages: 1024,
            max_dependencies: 16_384,
        }
    }
}

#[derive(Debug)]
pub struct ResolvedGraph {
    roots: Vec<PackageId>,
    packages: Vec<ResolvedPackage>,
}

/// Retains bucket identity and source path alongside a borrowed installation preview.
#[derive(Debug)]
pub struct ResolvedPlan<'a> {
    pub id: &'a PackageId,
    pub source: &'a Path,
    pub install: InstallPlan<'a>,
}

impl ResolvedGraph {
    pub fn roots(&self) -> &[PackageId] {
        &self.roots
    }

    /// Each package appears once, with dependencies before their dependents.
    /// Root order and each manifest's dependency order determine stable traversal.
    pub fn packages(&self) -> &[ResolvedPackage] {
        &self.packages
    }

    pub fn plans(&self, architecture: Architecture) -> Result<Vec<ResolvedPlan<'_>>, Error> {
        self.plans_with_policy(architecture, VerificationPolicy::default())
    }

    pub fn plans_with_policy(
        &self,
        architecture: Architecture,
        policy: VerificationPolicy,
    ) -> Result<Vec<ResolvedPlan<'_>>, Error> {
        self.packages
            .iter()
            .map(|package| {
                let install = package
                    .manifest()
                    .plan_with_policy(architecture, policy)
                    .map_err(|source| Error::PackagePlan {
                        package: package.id().to_string(),
                        source: Box::new(source),
                    })?;
                Ok(ResolvedPlan {
                    id: package.id(),
                    source: package.path(),
                    install,
                })
            })
            .collect()
    }
}

impl LocalRepository {
    pub fn resolve(&self, requests: &[PackageSpec]) -> Result<ResolvedGraph, Error> {
        self.resolve_with_limits(requests, ResolutionLimits::default())
    }

    pub fn resolve_with_limits(
        &self,
        requests: &[PackageSpec],
        limits: ResolutionLimits,
    ) -> Result<ResolvedGraph, Error> {
        let mut builder = Builder {
            repository: self,
            limits,
            nodes: Vec::new(),
            states: Vec::new(),
            order: Vec::new(),
            identities: HashMap::new(),
            requests: HashMap::new(),
            names: HashMap::new(),
            dependency_count: 0,
            catalogs: HashMap::new(),
        };
        let mut roots = Vec::new();
        let mut seen_roots = HashSet::new();

        for request in requests {
            let index = builder.load(request)?;
            if seen_roots.insert(index) {
                roots.push(builder.nodes[index].id().clone());
            }
            builder.visit(index)?;
        }

        // Move manifests into topological order without cloing their JSON.
        let mut nodes: Vec<_> = builder.nodes.into_iter().map(Some).collect();
        let packages = builder
            .order
            .into_iter()
            .map(|index| {
                nodes[index]
                    .take()
                    .expect("each resolved node is emitted exactly once")
            })
            .collect();

        Ok(ResolvedGraph { roots, packages })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    New,
    Visiting,
    Done,
}

struct Frame {
    node: usize,
    next_dependency: usize,
}

struct Builder<'a> {
    repository: &'a LocalRepository,
    limits: ResolutionLimits,
    nodes: Vec<ResolvedPackage>,
    states: Vec<State>,
    order: Vec<usize>,
    identities: HashMap<PackageId, usize>,
    requests: HashMap<PackageSpec, usize>,
    names: HashMap<String, usize>,
    dependency_count: usize,
    catalogs: HashMap<String, Vec<crate::repository::PackageLocation>>,
}

impl Builder<'_> {
    fn load(&mut self, request: &PackageSpec) -> Result<usize, Error> {
        if let Some(&index) = self.requests.get(request) {
            return Ok(index);
        }

        let location = self.repository.locate(request, &mut self.catalogs)?;
        if let Some(&index) = self.identities.get(&location.id) {
            self.requests.insert(request.clone(), index);
            return Ok(index);
        }
        if let Some(&index) = self.names.get(location.id.name()) {
            return Err(Error::PackageConflict {
                name: location.id.name().to_owned(),
                first: self.nodes[index].id().to_string(),
                second: location.id.to_string(),
            });
        }
        if self.nodes.len() >= self.limits.max_packages {
            return Err(Error::ResolutionLimit {
                resource: "packages",
                limit: self.limits.max_packages,
            });
        }

        let package = location.load()?;
        let index = self.nodes.len();

        self.identities.insert(package.id.clone(), index);
        self.requests.insert(request.clone(), index);
        self.names.insert(package.id.name().to_owned(), index);
        self.nodes.push(ResolvedPackage {
            package,
            dependencies: Vec::new(),
        });
        self.states.push(State::New);

        Ok(index)
    }

    // Explicit frames avoid recursion and call-stack growth on deep graphs.
    fn visit(&mut self, start: usize) -> Result<(), Error> {
        if self.states[start] == State::Done {
            return Ok(());
        }
        self.states[start] = State::Visiting;

        let mut stack = vec![Frame {
            node: start,
            next_dependency: 0,
        }];
        while let Some(frame) = stack.last_mut() {
            let node = frame.node;
            let dependencies = self.nodes[node]
                .manifest()
                .manifest()
                .depends
                .as_ref()
                .map_or(&[][..], |v| v.as_slice());

            if frame.next_dependency == dependencies.len() {
                self.states[node] = State::Done;
                self.order.push(node);
                stack.pop();
                continue;
            }

            if self.dependency_count >= self.limits.max_dependencies {
                return Err(Error::ResolutionLimit {
                    resource: "dependencies",
                    limit: self.limits.max_dependencies,
                });
            }

            let dependency: PackageSpec = dependencies[frame.next_dependency].parse()?;
            frame.next_dependency += 1;
            self.dependency_count += 1;

            let child = self.load(&dependency)?;
            let child_id = self.nodes[child].id().clone();
            self.nodes[node].dependencies.push(child_id);

            match self.states[child] {
                State::Done => {}
                State::New => {
                    self.states[child] = State::Visiting;
                    stack.push(Frame {
                        node: child,
                        next_dependency: 0,
                    });
                }
                State::Visiting => {
                    let start = stack
                        .iter()
                        .position(|f| f.node == child)
                        .expect("a visiting node is on the active stack");
                    let mut cycle: Vec<_> = stack[start..]
                        .iter()
                        .map(|f| self.nodes[f.node].id().to_string())
                        .collect();
                    cycle.push(self.nodes[child].id().to_string());
                    return Err(Error::DependencyCycle { cycle });
                }
            }
        }

        Ok(())
    }
}
