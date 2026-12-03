//! Dependency graph resolution against the registry index.
use crate::registry::RegistryIndex;
use crate::semver_ext;
use node_semver::Version;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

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
    /// The context (`name@version` or importer key) declaring the peer.
    pub required_by: String,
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
    /// The context (`name@version` or importer key) requiring the package.
    pub required_by: String,
}

/// The outcome of resolving a dependency graph against the registry index.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resolution {
    /// Resolved registry package instances as `(name, version)` pairs; one
    /// name may carry several versions, one per distinct request range.
    pub packages: BTreeSet<(String, String)>,
    /// Chosen dependency versions per context: an importer key (`.` or the
    /// workspace package path) or a `name@version` package instance.
    pub edges: BTreeMap<String, BTreeMap<String, String>>,
    /// Dependencies that could not be resolved.
    pub skipped: Vec<Skipped>,
    /// Peer dependency requests discovered on the way (including peers
    /// satisfied by auto-install).
    pub peer_requests: Vec<PeerRequest>,
    /// Package names the resolver auto-installed to satisfy peer ranges.
    pub auto_installed: BTreeSet<String>,
    /// Peer-suffixed context keys: plain `name@version` to the key with the
    /// `(peer@version)` segments appended, as pnpm writes them in snapshot
    /// keys and `.pnpm` directory names.
    pub instance_keys: BTreeMap<String, String>,
    /// `workspace:` dependencies bound to workspace packages.
    pub workspace_links: Vec<WorkspaceLink>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DepKind {
    Required,
    Optional,
    Peer,
}

/// Resolves the dependency graphs of every workspace importer with pnpm
/// semantics: one version per `(package, range)` request, several versions
/// of one package in parallel, npm prerelease rules, and auto-install of
/// peers into the contexts that require them.
pub fn resolve_graph(
    importers: &BTreeMap<String, Vec<(String, String)>>,
    workspace_versions: &BTreeMap<String, String>,
    index: &RegistryIndex,
) -> Resolution {
    let mut resolution = Resolution::default();
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    let mut choices: BTreeMap<(String, String), Option<String>> = BTreeMap::new();
    let mut queue: VecDeque<(String, String, String, DepKind, bool)> = VecDeque::new();

    for (context, dependencies) in importers {
        for (name, range) in dependencies {
            queue.push_back((
                context.clone(),
                name.clone(),
                range.clone(),
                DepKind::Required,
                false,
            ));
        }
    }

    while let Some((context, name, range, kind, optional_peer)) = queue.pop_front() {
        if !seen.insert((context.clone(), name.clone(), range.clone())) {
            continue;
        }

        if let Some(inner) = range.strip_prefix("workspace:") {
            if let Some(version) = workspace_versions.get(&name) {
                resolution.workspace_links.push(WorkspaceLink {
                    name,
                    version: version.clone(),
                    specifier: inner.to_string(),
                    required_by: context,
                });
            } else {
                resolution.skipped.push(Skipped {
                    name,
                    range,
                    reason: SkippedReason::WorkspaceProtocol,
                });
            }
            continue;
        }

        if kind == DepKind::Peer {
            resolution.peer_requests.push(PeerRequest {
                name: name.clone(),
                range: range.clone(),
                required_by: context.clone(),
            });
            if optional_peer {
                continue;
            }
            if let Some((peer_version, fresh)) =
                peer_version_for(&name, &range, index, &mut choices, &mut resolution.packages)
            {
                if fresh {
                    resolution.auto_installed.insert(name.clone());
                }
                resolution
                    .edges
                    .entry(context)
                    .or_default()
                    .insert(name.clone(), peer_version.clone());
                let instance = format!("{name}@{peer_version}");
                if let Some(entry) = index.entry(&name, &peer_version) {
                    for (dep_name, dep_range) in &entry.dependencies {
                        queue.push_back((
                            instance.clone(),
                            dep_name.clone(),
                            dep_range.clone(),
                            DepKind::Required,
                            false,
                        ));
                    }
                    for (dep_name, dep_range) in &entry.optional_dependencies {
                        queue.push_back((
                            instance.clone(),
                            dep_name.clone(),
                            dep_range.clone(),
                            DepKind::Optional,
                            false,
                        ));
                    }
                    for (dep_name, dep_range) in &entry.peer_dependencies {
                        let optional = entry.optional_peers.contains(dep_name);
                        queue.push_back((
                            instance.clone(),
                            dep_name.clone(),
                            dep_range.clone(),
                            DepKind::Peer,
                            optional,
                        ));
                    }
                }
            }
            continue;
        }

        let Some(chosen) = choose_version(&name, &range, index, &mut choices) else {
            let reason = match kind {
                DepKind::Optional => SkippedReason::OptionalNotSatisfiable,
                _ => skip_reason_for(&name, &range, index),
            };
            resolution.skipped.push(Skipped {
                name,
                range,
                reason,
            });
            continue;
        };

        resolution.packages.insert((name.clone(), chosen.clone()));
        resolution
            .edges
            .entry(context)
            .or_default()
            .insert(name.clone(), chosen.clone());
        let instance = format!("{name}@{chosen}");
        let Some(entry) = index.entry(&name, &chosen) else {
            continue;
        };
        for (dep_name, dep_range) in &entry.dependencies {
            queue.push_back((
                instance.clone(),
                dep_name.clone(),
                dep_range.clone(),
                DepKind::Required,
                false,
            ));
        }
        for (dep_name, dep_range) in &entry.optional_dependencies {
            queue.push_back((
                instance.clone(),
                dep_name.clone(),
                dep_range.clone(),
                DepKind::Optional,
                false,
            ));
        }
        for (dep_name, dep_range) in &entry.peer_dependencies {
            let optional = entry.optional_peers.contains(dep_name);
            queue.push_back((
                instance.clone(),
                dep_name.clone(),
                dep_range.clone(),
                DepKind::Peer,
                optional,
            ));
        }
    }

    resolution.instance_keys = instance_keys(&resolution, index);
    resolution
}

/// Builds the peer-suffixed context key of every resolved instance: each
/// peer the instance actually resolved joins as a `(peer@key)` segment,
/// peers sorted by name, and the peer's own suffix nests inside its
/// segment the way pnpm writes snapshot keys.
fn instance_keys(resolution: &Resolution, index: &RegistryIndex) -> BTreeMap<String, String> {
    let mut memo: BTreeMap<String, String> = BTreeMap::new();
    let mut computing: BTreeSet<String> = BTreeSet::new();
    for (name, version) in &resolution.packages {
        suffixed_key(name, version, resolution, index, &mut memo, &mut computing);
    }
    memo
}

fn suffixed_key(
    name: &str,
    version: &str,
    resolution: &Resolution,
    index: &RegistryIndex,
    memo: &mut BTreeMap<String, String>,
    computing: &mut BTreeSet<String>,
) -> String {
    let plain = format!("{name}@{version}");
    if let Some(done) = memo.get(&plain) {
        return done.clone();
    }
    if !computing.insert(plain.clone()) {
        return plain.clone();
    }
    let mut suffix = String::new();
    if let Some(edges) = resolution.edges.get(&plain)
        && let Some(entry) = index.entry(name, version)
    {
        for peer in entry.peer_dependencies.keys() {
            if let Some(peer_version) = edges.get(peer) {
                let peer_key = suffixed_key(peer, peer_version, resolution, index, memo, computing);
                suffix.push_str(&format!("({peer_key})"));
            }
        }
    }
    let key = if suffix.is_empty() {
        plain.clone()
    } else {
        format!("{plain}{suffix}")
    };
    computing.remove(&plain);
    memo.insert(plain, key.clone());
    key
}

/// Picks the highest version of `name` satisfying `range`, memoized per
/// `(name, range)` so identical requests share one version.
fn choose_version(
    name: &str,
    range: &str,
    index: &RegistryIndex,
    choices: &mut BTreeMap<(String, String), Option<String>>,
) -> Option<String> {
    let key = (name.to_string(), range.to_string());
    if let Some(cached) = choices.get(&key) {
        return cached.clone();
    }
    let entries = index.packages.get(name)?;
    let mut candidates: Vec<&Version> = entries
        .values()
        .map(|entry| &entry.version)
        .filter(|version| semver_ext::satisfies_strict(version, range))
        .collect();
    candidates.sort();
    let chosen = candidates.pop().map(|version| version.to_string());
    choices.insert(key, chosen.clone());
    chosen
}

/// Picks a peer version for `context`: the highest already-chosen instance
/// satisfying the range, or a freshly chosen one that joins the graph.
fn peer_version_for(
    name: &str,
    range: &str,
    index: &RegistryIndex,
    choices: &mut BTreeMap<(String, String), Option<String>>,
    packages: &mut BTreeSet<(String, String)>,
) -> Option<(String, bool)> {
    let mut existing: Vec<Version> = packages
        .iter()
        .filter(|(package_name, _)| package_name == name)
        .filter_map(|(_, version)| Version::parse(version).ok())
        .collect();
    existing.sort();
    if let Some(best) = existing.pop() {
        return Some((best.to_string(), false));
    }
    let chosen = choose_version(name, range, index, choices)?;
    packages.insert((name.to_string(), chosen.clone()));
    Some((chosen, true))
}

fn skip_reason_for(name: &str, range: &str, index: &RegistryIndex) -> SkippedReason {
    if !index.packages.contains_key(name) {
        return SkippedReason::UnknownPackage;
    }
    if !semver_ext::range_is_parsable(range) {
        return SkippedReason::InvalidRange(String::from("range syntax is not valid npm"));
    }
    SkippedReason::NoMatchingVersion
}
