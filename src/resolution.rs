//! Dependency graph resolution against the registry index.
use crate::registry::RegistryIndex;
use node_semver::Version;
use std::collections::{BTreeMap, HashSet, VecDeque};

/// A dependency that could not be resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct Skipped {
    /// The dependency name.
    pub name: String,
    /// The range as declared in the requesting manifest.
    pub range: String,
    /// Why the dependency was skipped.
    pub reason: SkippedReason,
}

/// Why a dependency was skipped during resolution.
#[derive(Debug, Clone, PartialEq)]
pub enum SkippedReason {
    /// The package is not present in the registry index.
    UnknownPackage,
    /// The range string is not valid npm range syntax.
    InvalidRange(String),
    /// No indexed version of the package satisfies the range.
    NoMatchingVersion,
    /// A `workspace:` dependency with no matching workspace package.
    WorkspaceProtocol,
    /// A local protocol (`file:`, `link:`, ...) the caller does not support.
    UnsupportedProtocol(String),
    /// An optional dependency whose range cannot be satisfied.
    OptionalNotSatisfiable,
}

/// An unmet peer dependency request discovered during resolution.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerRequest {
    /// The peer package name.
    pub name: String,
    /// The peer range as declared.
    pub range: String,
    /// The package (or workspace package) declaring the peer.
    pub required_by: String,
}

/// Two ranges of the same package resolving to different versions.
#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    /// The package name.
    pub name: String,
    /// The version kept by the first-wins resolution.
    pub kept_version: String,
    /// The version that was rejected.
    pub rejected_version: String,
    /// The range that asked for the rejected version.
    pub requested_range: String,
}

/// A `workspace:` dependency resolved to a workspace package.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceLink {
    /// The workspace package name.
    pub name: String,
    /// The workspace package version.
    pub version: String,
    /// The inner specifier (`workspace:<specifier>` without the prefix).
    pub specifier: String,
    /// Who required the dependency.
    pub required_by: String,
}

/// The outcome of resolving a dependency graph against the registry index.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resolution {
    /// Resolved packages as `name` to `version`.
    pub packages: BTreeMap<String, String>,
    /// First-wins version conflicts encountered on the way.
    pub conflicts: Vec<Conflict>,
    /// Dependencies that could not be resolved.
    pub skipped: Vec<Skipped>,
    /// Peer dependency requests discovered on the way.
    pub peer_requests: Vec<PeerRequest>,
    /// `workspace:` dependencies bound to workspace packages.
    pub workspace_links: Vec<WorkspaceLink>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DepKind {
    Required,
    Optional,
}

/// Resolves a dependency graph breadth-first with first-wins conflict
/// handling and no workspace knowledge.
pub fn resolve(root_dependencies: &[(String, String)], index: &RegistryIndex) -> Resolution {
    resolve_inner(root_dependencies, index, &BTreeMap::new())
}

/// Resolves like [`resolve`], additionally binding `workspace:` ranges to
/// the supplied `workspace_versions` map (`name` to `version`).
pub fn resolve_with_workspaces(
    root_dependencies: &[(String, String)],
    index: &RegistryIndex,
    workspace_versions: &BTreeMap<String, String>,
) -> Resolution {
    resolve_inner(root_dependencies, index, workspace_versions)
}

fn resolve_inner(
    root_dependencies: &[(String, String)],
    index: &RegistryIndex,
    workspace_versions: &BTreeMap<String, String>,
) -> Resolution {
    let mut resolution = Resolution::default();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut resolved: BTreeMap<String, String> = BTreeMap::new();
    let mut queue: VecDeque<(String, String, DepKind)> = VecDeque::new();

    for (name, range) in root_dependencies {
        queue.push_back((name.clone(), range.clone(), DepKind::Required));
    }

    while let Some((name, range, kind)) = queue.pop_front() {
        if !seen.insert((name.clone(), range.clone())) {
            continue;
        }

        if let Some(inner) = range.strip_prefix("workspace:") {
            if let Some(version) = workspace_versions.get(&name) {
                resolution.workspace_links.push(WorkspaceLink {
                    name: name.clone(),
                    version: version.clone(),
                    specifier: inner.to_string(),
                    required_by: String::from("<workspace>"),
                });
            } else {
                resolution.skipped.push(Skipped {
                    name: name.clone(),
                    range: range.clone(),
                    reason: SkippedReason::WorkspaceProtocol,
                });
            }
            continue;
        }

        let Some(entries) = index.packages.get(&name) else {
            let reason = match kind {
                DepKind::Optional => SkippedReason::OptionalNotSatisfiable,
                _ => SkippedReason::UnknownPackage,
            };
            resolution.skipped.push(Skipped {
                name: name.clone(),
                range: range.clone(),
                reason,
            });
            continue;
        };

        let requirement = match node_semver::Range::parse(&range) {
            Ok(req) => req,
            Err(e) => {
                resolution.skipped.push(Skipped {
                    name: name.clone(),
                    range: range.clone(),
                    reason: SkippedReason::InvalidRange(e.to_string()),
                });
                continue;
            }
        };

        let mut candidates: Vec<&Version> = entries
            .values()
            .map(|e| &e.version)
            .filter(|v| requirement.satisfies(v))
            .collect();
        candidates.sort();
        let Some(chosen) = candidates.pop().map(|v| v.to_string()) else {
            let reason = match kind {
                DepKind::Optional => SkippedReason::OptionalNotSatisfiable,
                _ => SkippedReason::NoMatchingVersion,
            };
            resolution.skipped.push(Skipped {
                name: name.clone(),
                range: range.clone(),
                reason,
            });
            continue;
        };

        if let Some(existing) = resolved.get(&name) {
            if existing != &chosen {
                resolution.conflicts.push(Conflict {
                    name: name.clone(),
                    kept_version: existing.clone(),
                    rejected_version: chosen.clone(),
                    requested_range: range.clone(),
                });
            }
            if let Some(entry) = index.packages.get(&name).and_then(|v| v.get(&chosen)) {
                for (dep_name, dep_range) in &entry.dependencies {
                    queue.push_back((dep_name.clone(), dep_range.clone(), DepKind::Required));
                }
            }
            continue;
        }

        resolved.insert(name.clone(), chosen.clone());
        let Some(entry) = index.packages.get(&name).and_then(|v| v.get(&chosen)) else {
            continue;
        };
        for (dep_name, dep_range) in &entry.dependencies {
            queue.push_back((dep_name.clone(), dep_range.clone(), DepKind::Required));
        }
        for (dep_name, dep_range) in &entry.optional_dependencies {
            queue.push_back((dep_name.clone(), dep_range.clone(), DepKind::Optional));
        }
        for (dep_name, dep_range) in &entry.peer_dependencies {
            resolution.peer_requests.push(PeerRequest {
                name: dep_name.clone(),
                range: dep_range.clone(),
                required_by: name.clone(),
            });
        }
    }

    resolution.packages = resolved;
    resolution
}
