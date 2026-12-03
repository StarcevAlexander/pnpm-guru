//! The one-shot installer: reads `package.json`, resolves, downloads,
//! assembles the pnpm layout and writes the lockfile.

use crate::bins::{link_bins, link_context_bins};
#[cfg(feature = "registry")]
use crate::client::{RegistryClient, RegistryError};
use crate::lifecycle;
use crate::lockfile::Settings;
use crate::lockfile::{
    DependencyEntry, ImporterEntry, LOCKFILE_VERSION, Lockfile, PackageRecord, ResolutionInfo,
    SnapshotRecord, parse_lockfile, write_lockfile,
};
use crate::manifest::PackageManifest;
use crate::node_modules::{AssembleError, assemble, create_alias, link_into};
#[cfg(feature = "registry")]
use crate::npmrc::Npmrc;
use crate::npmrc::{self};
use crate::package::PackageJson;
use crate::registry::RegistryIndex;
#[cfg(feature = "registry")]
use crate::resolution::resolve_graph;
use crate::resolution::{PeerRequest, Resolution, Skipped, SkippedReason};
use crate::store::ContentStore;
use crate::tarball::TarballError;
#[cfg(feature = "registry")]
use crate::tarball::unpack_tarball;
use crate::workspaces::{self, WorkspacePackage};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_REGISTRY_URL: &str = "https://registry.npmjs.org";

/// Knobs for [`install`].
#[derive(Debug, Clone)]
pub struct InstallOptions {
    /// Registry base URL (only used when the `registry` feature is on).
    pub registry: String,
    /// Skip `devDependencies` when `true`.
    pub production: bool,
    /// Skip lifecycle scripts (root and per-package) when `true`.
    pub ignore_scripts: bool,
    /// Reassemble from the store and lockfile without touching the network.
    pub offline: bool,
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self {
            registry: DEFAULT_REGISTRY_URL.to_string(),
            production: false,
            ignore_scripts: false,
            offline: false,
        }
    }
}

/// One package that landed in `node_modules` during the install.
#[derive(Debug, Clone)]
pub struct InstalledPackage {
    /// Package name.
    pub name: String,
    /// Installed version.
    pub version: String,
    /// Files written from store blobs (0 for locally linked packages).
    pub files: usize,
    /// Bin commands linked into `node_modules/.bin`.
    pub bins: Vec<String>,
    /// Lifecycle scripts that actually ran.
    pub scripts_run: Vec<String>,
}

/// A peer dependency symlink created inside a package's `.pnpm` context.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerLink {
    /// The package whose context received the link.
    pub package: String,
    /// That package's version.
    pub version: String,
    /// The peer package name.
    pub peer: String,
    /// The peer version that was linked.
    pub peer_version: String,
}

/// A locally linked package (`workspace:`, `file:` or `link:`).
#[derive(Debug, Clone, PartialEq)]
pub struct LocalPackage {
    /// Package name from its own manifest.
    pub name: String,
    /// Package version.
    pub version: String,
    /// Which protocol linked it: `workspace`, `file` or `link`.
    pub protocol: String,
    /// The source directory relative to the project root.
    pub source: String,
}

/// Everything the install decided, linked and wrote.
#[derive(Debug, Default)]
pub struct InstallReport {
    /// Packages that landed in `node_modules` (registry and local).
    pub installed: Vec<InstalledPackage>,
    /// Dependencies that could not be resolved.
    pub skipped: Vec<Skipped>,
    /// Peer requests that could not be satisfied.
    pub peer_requests: Vec<PeerRequest>,
    /// Peer symlinks created inside `.pnpm` contexts.
    pub peer_links: Vec<PeerLink>,
    /// Locally linked packages with their protocol and source.
    pub local_packages: Vec<LocalPackage>,
    /// Whether `pnpm-lock.yaml` was written.
    pub lockfile_written: bool,
}

/// Errors an install can fail with.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// Filesystem failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// A `package.json` failed to deserialize.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// Lockfile read/write failure.
    #[error("lockfile error: {0}")]
    Lockfile(#[from] crate::lockfile::LockfileError),
    /// Tarball verification or unpacking failure.
    #[error("tarball error: {0}")]
    Tarball(#[from] TarballError),
    /// Store-to-layout assembly failure.
    #[error("assemble error: {0}")]
    Assemble(#[from] AssembleError),
    /// Bin linking failure.
    #[error("bin error: {0}")]
    Bin(#[from] crate::bins::BinError),
    /// Registry request failure (`registry` feature only).
    #[cfg(feature = "registry")]
    #[error("registry error: {0}")]
    Registry(#[from] crate::client::RegistryError),
    /// The `registry` feature is off and a network install was requested.
    #[error(
        "network installs require the `registry` feature; use offline mode or enable the feature"
    )]
    RegistryDisabled,
    /// A lifecycle script failed.
    #[error("script error: {0}")]
    Script(#[from] crate::lifecycle::ScriptError),
    /// Offline mode without an existing `pnpm-lock.yaml`.
    #[error("offline install needs a pnpm-lock.yaml")]
    OfflineNeedsLockfile,
    /// Offline mode lacks the stored manifest of a previously installed package.
    #[error("no stored manifest for {name}@{version}; run an online install first")]
    MissingManifest {
        /// The package name.
        name: String,
        /// The package version.
        version: String,
    },
    /// The packument has no tarball URL for the chosen version.
    #[error("packument for {name} has no tarball for {version}")]
    MissingTarball {
        /// The package name.
        name: String,
        /// The package version.
        version: String,
    },
}

struct LocalDependency {
    name: String,
    version: String,
    protocol: String,
    source: PathBuf,
    relative: String,
    package_json: PackageJson,
}

/// Installs the dependencies of the project at `project`: resolves the
/// graph, fetches and verifies tarballs, assembles the pnpm `node_modules`
/// layout (with local `workspace:`/`file:`/`link:` links, peer links and
/// `.pnpm/node_modules` hoisting), runs lifecycle scripts and writes
/// `pnpm-lock.yaml` v9.
pub fn install(project: &Path, options: &InstallOptions) -> Result<InstallReport, InstallError> {
    let raw = fs::read_to_string(project.join("package.json"))?;
    let root = PackageJson::parse(&raw)?;
    let node_modules = project.join("node_modules");
    let store = ContentStore::new(node_modules.join(".pnpm-guru").join("store"));
    let manifests_dir = node_modules.join(".pnpm-guru").join("manifests");
    fs::create_dir_all(&manifests_dir)?;

    let workspace_packages =
        discover_workspaces(project, &workspaces::patterns_for_project(project));

    let mut dependencies = root.production_dependencies();
    if !options.production {
        dependencies.extend(root.dev_dependencies());
    }
    let dependencies = sorted_unique(dependencies);

    let mut report = InstallReport::default();

    let mut locals: BTreeMap<String, LocalDependency> = BTreeMap::new();
    let mut extra_installable: Vec<(String, String)> = Vec::new();
    collect_local_dependencies(
        project,
        &dependencies,
        &workspace_packages,
        &mut locals,
        &mut extra_installable,
        &mut report,
    )?;
    let mut installable: Vec<(String, String)> = dependencies
        .iter()
        .filter(|(_name, range)| {
            !range.starts_with("workspace:")
                && !range.starts_with("file:")
                && !range.starts_with("link:")
        })
        .cloned()
        .collect();
    installable.extend(extra_installable);
    let installable = sorted_unique(installable);

    if !options.offline && !options.ignore_scripts {
        run_root_script(&root, "preinstall", project, &node_modules)?;
    }

    #[cfg(feature = "registry")]
    let workspace_versions: BTreeMap<String, String> = workspace_packages
        .values()
        .map(|package| (package.name.clone(), package.version.clone()))
        .collect();
    let workspace_relatives: BTreeMap<String, String> = workspace_packages
        .values()
        .map(|package| (package.name.clone(), relative_to(project, &package.dir)))
        .collect();
    let mut importers: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    importers.insert(String::from("."), installable.clone());
    for package in workspace_packages.values() {
        let mut deps = package.package_json.production_dependencies();
        if !options.production {
            deps.extend(package.package_json.dev_dependencies());
        }
        let deps: Vec<(String, String)> = sorted_unique(deps)
            .into_iter()
            .filter(|(_name, range)| !is_local_range(range))
            .collect();
        importers.insert(relative_to(project, &package.dir), deps);
    }

    let npmrc = npmrc::load_for(project);
    let effective_registry = if options.registry == DEFAULT_REGISTRY_URL {
        npmrc
            .default_registry
            .clone()
            .unwrap_or_else(|| options.registry.clone())
    } else {
        options.registry.clone()
    };
    let (resolution, index) = if options.offline {
        resolve_offline(project, &installable, &mut report)?
    } else {
        #[cfg(feature = "registry")]
        {
            resolve_online(
                &effective_registry,
                &npmrc,
                &importers,
                &workspace_versions,
                &mut report,
            )?
        }
        #[cfg(not(feature = "registry"))]
        {
            let _ = (&npmrc, &effective_registry);
            return Err(InstallError::RegistryDisabled);
        }
    };
    let root_edges = resolution.edges.get(".").cloned().unwrap_or_default();

    let mut installed: Vec<InstalledPackage> = Vec::new();
    for (name, version) in topological_install_order(&resolution) {
        let plain_key = format!("{name}@{version}");
        let instance_key = resolution
            .instance_keys
            .get(&plain_key)
            .cloned()
            .unwrap_or_else(|| plain_key.clone());
        let manifest = if options.offline {
            load_manifest(&manifests_dir, name.as_str(), version.as_str())?
        } else {
            #[cfg(feature = "registry")]
            {
                let entry = index
                    .entry(name.as_str(), version.as_str())
                    .ok_or_else(|| InstallError::MissingTarball {
                        name: name.clone(),
                        version: version.clone(),
                    })?;
                let tarball_url =
                    entry
                        .tarball
                        .clone()
                        .ok_or_else(|| InstallError::MissingTarball {
                            name: name.clone(),
                            version: version.clone(),
                        })?;
                let bytes = RegistryClient::new(&effective_registry).tarball(&tarball_url)?;
                let unpacked = unpack_tarball(
                    &store,
                    &bytes,
                    entry.integrity.as_deref(),
                    name.as_str(),
                    version.as_str(),
                )?;
                save_manifest(
                    &manifests_dir,
                    name.as_str(),
                    version.as_str(),
                    &unpacked.manifest,
                )?;
                unpacked.manifest
            }
            #[cfg(not(feature = "registry"))]
            {
                return Err(InstallError::RegistryDisabled);
            }
        };
        let assembled = assemble(&store, &manifest, &node_modules, &instance_key)?;
        let root_dep = root_edges.get(name.as_str()).map(String::as_str) == Some(version.as_str())
            || resolution.auto_installed.contains(name.as_str());
        if root_dep {
            create_alias(&assembled.real_dir, &node_modules.join(name.as_str()))?;
        }
        let installed_json = read_package_json(&assembled.real_dir)?;
        let context = assembled
            .real_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| node_modules.clone());
        if let Some(context_edges) = resolution.edges.get(&plain_key) {
            for (dep_name, dep_version) in context_edges {
                let dep_key = resolution
                    .instance_keys
                    .get(&format!("{dep_name}@{dep_version}"))
                    .cloned()
                    .unwrap_or_else(|| format!("{dep_name}@{dep_version}"));
                let dep_real = node_modules
                    .join(".pnpm")
                    .join(dep_key)
                    .join("node_modules")
                    .join(dep_name);
                if !dep_real.exists() {
                    continue;
                }
                let Ok(dep_json) = read_package_json(&dep_real) else {
                    continue;
                };
                let _ = link_context_bins(&context, dep_name, &dep_json, &dep_real);
            }
        }
        let context_bin = context.join(".bin");
        let context_bin = context_bin.exists().then_some(context_bin);
        let scripts_run = if options.offline || options.ignore_scripts {
            Vec::new()
        } else {
            run_dependency_scripts(
                &installed_json,
                &assembled.real_dir,
                &node_modules,
                context_bin.as_deref(),
            )?
        };
        let bins = if root_dep {
            link_bins(&node_modules, &installed_json, &assembled.real_dir)?
        } else {
            Vec::new()
        };
        installed.push(InstalledPackage {
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            files: assembled.files_linked,
            bins,
            scripts_run,
        });
    }

    for local in locals.values() {
        let local_installed = install_local(project, local, &node_modules)?;
        installed.push(local_installed);
        report.local_packages.push(LocalPackage {
            name: local.name.clone(),
            version: local.version.clone(),
            protocol: local.protocol.clone(),
            source: local.relative.clone(),
        });
    }

    link_peer_and_dep_context(&resolution, &index, &locals, &node_modules, &mut report);

    report.installed = installed;

    let pnpm_shared = node_modules.join(".pnpm").join("node_modules");
    for (name, version) in &resolution.packages {
        let root_dep = root_edges.get(name).map(String::as_str) == Some(version.as_str())
            || resolution.auto_installed.contains(name);
        if root_dep {
            continue;
        }
        let dep_key = resolution
            .instance_keys
            .get(&format!("{name}@{version}"))
            .cloned()
            .unwrap_or_else(|| format!("{name}@{version}"));
        let target = node_modules
            .join(".pnpm")
            .join(dep_key)
            .join("node_modules")
            .join(name);
        let _ = link_into(&pnpm_shared, name, &target);
    }

    let mut lockfile = build_lockfile(&resolution, &index);
    let root_production = root.production_dependencies();
    let root_dev = if options.production {
        Vec::new()
    } else {
        root.dev_dependencies()
    };
    let root_optional = root.optional_dependencies();
    lockfile.importers.insert(
        String::from("."),
        importer_entry(
            &root_production,
            &root_dev,
            &root_optional,
            &locals,
            &root_edges,
            &index,
        ),
    );
    for package in workspace_packages.values() {
        let key = relative_to(project, &package.dir);
        let Some(context_edges) = resolution.edges.get(&key) else {
            continue;
        };
        let mut entry = ImporterEntry::default();
        for (dep_name, specifier) in package.package_json.production_dependencies() {
            let version = importer_version_for(
                &dep_name,
                &specifier,
                context_edges,
                &workspace_relatives,
                &index,
            );
            entry
                .dependencies
                .insert(dep_name, DependencyEntry::new(specifier, version));
        }
        if !options.production {
            for (dep_name, specifier) in package.package_json.dev_dependencies() {
                let version = importer_version_for(
                    &dep_name,
                    &specifier,
                    context_edges,
                    &workspace_relatives,
                    &index,
                );
                entry
                    .dev_dependencies
                    .insert(dep_name, DependencyEntry::new(specifier, version));
            }
        }
        for (dep_name, specifier) in package.package_json.optional_dependencies() {
            let version = importer_version_for(
                &dep_name,
                &specifier,
                context_edges,
                &workspace_relatives,
                &index,
            );
            entry
                .optional_dependencies
                .insert(dep_name, DependencyEntry::new(specifier, version));
        }
        lockfile.importers.insert(key, entry);
    }
    fs::write(project.join("pnpm-lock.yaml"), write_lockfile(&lockfile)?)?;
    report.lockfile_written = true;

    if !options.offline && !options.ignore_scripts {
        for script in ["install", "postinstall"] {
            run_root_script(&root, script, project, &node_modules)?;
        }
    }

    Ok(report)
}

fn discover_workspaces(project: &Path, patterns: &[String]) -> BTreeMap<String, WorkspacePackage> {
    let mut out = BTreeMap::new();
    for package in workspaces::discover(project, patterns) {
        out.insert(package.name.clone(), package);
    }
    out
}

fn collect_local_dependencies(
    project: &Path,
    root_dependencies: &[(String, String)],
    workspace_packages: &BTreeMap<String, WorkspacePackage>,
    locals: &mut BTreeMap<String, LocalDependency>,
    extra_installable: &mut Vec<(String, String)>,
    report: &mut InstallReport,
) -> Result<(), InstallError> {
    let mut queue: VecDeque<(String, String)> = VecDeque::new();
    for (name, range) in root_dependencies {
        if is_local_range(range) {
            queue.push_back((name.clone(), range.clone()));
        }
    }
    while let Some((name, range)) = queue.pop_front() {
        if locals.contains_key(&name) {
            continue;
        }
        let (protocol, target_relative) = match split_local_range(&range) {
            Some(pair) => pair,
            None => {
                report.skipped.push(Skipped {
                    name,
                    range,
                    reason: SkippedReason::UnsupportedProtocol(String::from("local")),
                });
                continue;
            }
        };
        let Some(local) = build_local_dependency(
            project,
            &name,
            &range,
            &protocol,
            &target_relative,
            workspace_packages,
            report,
        )?
        else {
            continue;
        };
        for (dep_name, dep_range) in local
            .package_json
            .production_dependencies()
            .into_iter()
            .chain(local.package_json.dev_dependencies())
        {
            if is_local_range(&dep_range) {
                queue.push_back((dep_name, dep_range));
            } else {
                extra_installable.push((dep_name, dep_range));
            }
        }
        locals.insert(name, local);
    }
    Ok(())
}

fn is_local_range(range: &str) -> bool {
    range.starts_with("workspace:") || range.starts_with("file:") || range.starts_with("link:")
}

fn split_local_range(range: &str) -> Option<(String, String)> {
    let (protocol, rest) = range.split_once(':')?;
    Some((protocol.to_string(), rest.to_string()))
}

#[allow(clippy::too_many_arguments)]
fn build_local_dependency(
    project: &Path,
    name: &str,
    range: &str,
    protocol: &str,
    target_relative: &str,
    workspace_packages: &BTreeMap<String, WorkspacePackage>,
    report: &mut InstallReport,
) -> Result<Option<LocalDependency>, InstallError> {
    match protocol {
        "workspace" => {
            let Some(package) = workspace_packages.get(name) else {
                report.skipped.push(Skipped {
                    name: name.to_string(),
                    range: range.to_string(),
                    reason: SkippedReason::WorkspaceProtocol,
                });
                return Ok(None);
            };
            let version = package.version.clone();
            if specifier_mismatch(range, &version) {
                report.skipped.push(Skipped {
                    name: name.to_string(),
                    range: range.to_string(),
                    reason: SkippedReason::NoMatchingVersion,
                });
                return Ok(None);
            }
            Ok(Some(LocalDependency {
                name: name.to_string(),
                version,
                protocol: String::from("workspace"),
                source: package.dir.clone(),
                relative: relative_to(project, &package.dir),
                package_json: package.package_json.clone(),
            }))
        }
        "file" | "link" => {
            let target = project.join(target_relative);
            let Ok(raw) = fs::read_to_string(target.join("package.json")) else {
                report.skipped.push(Skipped {
                    name: name.to_string(),
                    range: range.to_string(),
                    reason: SkippedReason::UnsupportedProtocol(protocol.to_string()),
                });
                return Ok(None);
            };
            let package_json = PackageJson::parse(&raw)?;
            let target_name = package_json
                .name
                .clone()
                .unwrap_or_else(|| name.to_string());
            if target_name != name {
                report.skipped.push(Skipped {
                    name: name.to_string(),
                    range: range.to_string(),
                    reason: SkippedReason::InvalidRange(format!(
                        "local package name is {target_name:?}, not {name:?}"
                    )),
                });
                return Ok(None);
            }
            let version = package_json
                .version
                .clone()
                .unwrap_or_else(|| String::from("0.0.0"));
            Ok(Some(LocalDependency {
                name: name.to_string(),
                version,
                protocol: protocol.to_string(),
                source: target,
                relative: target_relative.to_string(),
                package_json,
            }))
        }
        other => {
            report.skipped.push(Skipped {
                name: name.to_string(),
                range: range.to_string(),
                reason: SkippedReason::UnsupportedProtocol(other.to_string()),
            });
            Ok(None)
        }
    }
}

fn specifier_mismatch(range: &str, version: &str) -> bool {
    let Some(inner) = range.strip_prefix("workspace:") else {
        return false;
    };
    if inner == "*" || inner.is_empty() {
        return false;
    }
    match (
        node_semver::Range::parse(inner),
        node_semver::Version::parse(version),
    ) {
        (Ok(requirement), Ok(actual)) => !requirement.satisfies(&actual),
        _ => false,
    }
}

fn relative_to(project: &Path, dir: &Path) -> String {
    dir.strip_prefix(project)
        .map(|rest| rest.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| dir.to_string_lossy().replace('\\', "/"))
}

fn install_local(
    project: &Path,
    local: &LocalDependency,
    node_modules: &Path,
) -> Result<InstalledPackage, InstallError> {
    let _ = project;
    if local.protocol == "link" {
        link_into(node_modules, &local.name, &local.source)?;
        let bins = link_bins(node_modules, &local.package_json, &local.source)?;
        return Ok(InstalledPackage {
            name: local.name.clone(),
            version: local.version.clone(),
            files: 0,
            bins,
            scripts_run: Vec::new(),
        });
    }
    let context = node_modules
        .join(".pnpm")
        .join(format!("{}@{}", local.name, local.version))
        .join("node_modules");
    link_into(&context, &local.name, &local.source)?;
    let real_dir = context.join(&local.name);
    link_into(node_modules, &local.name, &real_dir)?;
    let bins = link_bins(node_modules, &local.package_json, &real_dir)?;
    Ok(InstalledPackage {
        name: local.name.clone(),
        version: local.version.clone(),
        files: 0,
        bins,
        scripts_run: Vec::new(),
    })
}

fn link_peer_and_dep_context(
    resolution: &Resolution,
    index: &RegistryIndex,
    locals: &BTreeMap<String, LocalDependency>,
    node_modules: &Path,
    report: &mut InstallReport,
) {
    let link_target = |name: &str, version: &str| -> Option<PathBuf> {
        let plain = format!("{name}@{version}");
        let instance_key = resolution
            .instance_keys
            .get(&plain)
            .cloned()
            .unwrap_or(plain);
        let target = node_modules
            .join(".pnpm")
            .join(instance_key)
            .join("node_modules")
            .join(name);
        target.exists().then_some(target)
    };
    let highest_instance = |name: &str| -> Option<String> {
        let mut versions: Vec<node_semver::Version> = resolution
            .packages
            .iter()
            .filter(|(package_name, _)| package_name == name)
            .filter_map(|(_, version)| node_semver::Version::parse(version).ok())
            .collect();
        versions.sort();
        versions.pop().map(|version| version.to_string())
    };
    let lookup = |context: &str, name: &str| -> Option<String> {
        resolution
            .edges
            .get(context)
            .and_then(|edges| edges.get(name))
            .cloned()
            .or_else(|| highest_instance(name))
    };
    for (name, version) in &resolution.packages {
        let plain = format!("{name}@{version}");
        let instance = resolution
            .instance_keys
            .get(&plain)
            .cloned()
            .unwrap_or_else(|| plain.clone());
        let Some(context_edges) = resolution.edges.get(&plain) else {
            continue;
        };
        let context = node_modules
            .join(".pnpm")
            .join(&instance)
            .join("node_modules");
        let peer_names: BTreeSet<String> = index
            .entry(name, version)
            .map(|entry| entry.peer_dependencies.keys().cloned().collect())
            .unwrap_or_default();
        for (dep, dep_version) in context_edges {
            let Some(target) = link_target(dep, dep_version) else {
                continue;
            };
            let _ = link_into(&context, dep, &target);
            if peer_names.contains(dep) {
                report.peer_links.push(PeerLink {
                    package: name.clone(),
                    version: version.clone(),
                    peer: dep.clone(),
                    peer_version: dep_version.clone(),
                });
            }
        }
    }
    for local in locals.values() {
        if local.protocol == "link" {
            continue;
        }
        let local_context = format!("{}@{}", local.name, local.version);
        let context = node_modules
            .join(".pnpm")
            .join(&local_context)
            .join("node_modules");
        for (dep, dep_range) in local.package_json.production_dependencies() {
            if is_local_range(&dep_range) {
                continue;
            }
            let Some(dep_version) = lookup(&local_context, &dep) else {
                continue;
            };
            let Some(target) = link_target(&dep, &dep_version) else {
                continue;
            };
            let _ = link_into(&context, &dep, &target);
        }
        for (peer, _range) in local.package_json.peer_dependencies.clone() {
            let peer_version = match lookup(&local_context, &peer) {
                Some(version) => version,
                None => match locals.get(&peer) {
                    Some(local_peer) => local_peer.version.clone(),
                    None => continue,
                },
            };
            let Some(target) = link_target(&peer, &peer_version) else {
                continue;
            };
            let _ = link_into(&context, &peer, &target);
            report.peer_links.push(PeerLink {
                package: local.name.clone(),
                version: local.version.clone(),
                peer: peer.clone(),
                peer_version: peer_version.clone(),
            });
        }
    }
}

/// Orders package instances so every dependency is installed before its
/// dependents (deterministic Kahn with alphabetical fallback for cycles).
fn topological_install_order(resolution: &Resolution) -> Vec<(String, String)> {
    let instances: Vec<(String, String)> = resolution.packages.iter().cloned().collect();
    let position_of: BTreeMap<String, usize> = instances
        .iter()
        .enumerate()
        .map(|(position, (name, version))| (format!("{name}@{version}"), position))
        .collect();
    let mut dependents_of: Vec<Vec<usize>> = vec![Vec::new(); instances.len()];
    let mut indegree = vec![0usize; instances.len()];
    for (position, (name, version)) in instances.iter().enumerate() {
        let key = format!("{name}@{version}");
        let Some(edges) = resolution.edges.get(&key) else {
            continue;
        };
        for (dep_name, dep_version) in edges {
            if let Some(&dep_position) = position_of.get(&format!("{dep_name}@{dep_version}"))
                && dep_position != position
            {
                dependents_of[dep_position].push(position);
                indegree[position] += 1;
            }
        }
    }
    let mut ready: BTreeSet<usize> = (0..instances.len())
        .filter(|&position| indegree[position] == 0)
        .collect();
    let mut order = Vec::with_capacity(instances.len());
    let mut emitted = vec![false; instances.len()];
    while let Some(&position) = ready.iter().next() {
        ready.remove(&position);
        emitted[position] = true;
        order.push(position);
        let dependents = dependents_of[position].clone();
        for dependent in dependents {
            indegree[dependent] -= 1;
            if indegree[dependent] == 0 {
                ready.insert(dependent);
            }
        }
    }
    for (position, emitted_flag) in emitted.iter().enumerate() {
        if !*emitted_flag {
            order.push(position);
        }
    }
    order
        .into_iter()
        .map(|position| instances[position].clone())
        .collect()
}

fn run_root_script(
    root: &PackageJson,
    script: &str,
    project: &Path,
    node_modules: &Path,
) -> Result<(), InstallError> {
    if let Some(line) = root.scripts.get(script) {
        let name = root.name.as_deref().unwrap_or("<root>");
        let version = root.version.as_deref().unwrap_or("0.0.0");
        let bins = vec![node_modules.join(".bin")];
        lifecycle::run_script(
            name,
            script,
            line,
            project,
            &lifecycle::package_env(name, version, project, node_modules, &bins),
        )?;
    }
    Ok(())
}

fn run_dependency_scripts(
    package_json: &PackageJson,
    real_dir: &Path,
    node_modules: &Path,
    context_bin: Option<&Path>,
) -> Result<Vec<String>, InstallError> {
    let name = package_json
        .name
        .clone()
        .unwrap_or_else(|| String::from("<package>"));
    let version = package_json
        .version
        .clone()
        .unwrap_or_else(|| String::from("0.0.0"));
    let mut bins = vec![node_modules.join(".bin")];
    if let Some(context_bin) = context_bin {
        bins.push(context_bin.to_path_buf());
    }
    let env = lifecycle::package_env(&name, &version, real_dir, node_modules, &bins);
    let mut run = Vec::new();
    for (script, line) in lifecycle::lifecycle_scripts(&package_json.scripts) {
        lifecycle::run_script(&name, &script, &line, real_dir, &env)?;
        run.push(script);
    }
    Ok(run)
}

#[cfg(feature = "registry")]
fn resolve_online(
    registry: &str,
    npmrc: &Npmrc,
    importers: &BTreeMap<String, Vec<(String, String)>>,
    workspace_versions: &BTreeMap<String, String>,
    report: &mut InstallReport,
) -> Result<(Resolution, RegistryIndex), InstallError> {
    let client = RegistryClient::new(registry);
    let mut scoped_clients: BTreeMap<String, RegistryClient> = BTreeMap::new();
    let mut index = RegistryIndex::default();
    let mut fetched: BTreeSet<String> = BTreeSet::new();
    let mut missing_from_registry: BTreeSet<String> = BTreeSet::new();
    let resolution = loop {
        for dependencies in importers.values() {
            for (name, _) in dependencies {
                if fetched.insert(name.clone()) {
                    let scope_client = scoped_client(name, npmrc, &mut scoped_clients);
                    match scope_client {
                        Some(scope_client) => fetch_packument(
                            scope_client,
                            name,
                            &mut index,
                            &mut missing_from_registry,
                        )?,
                        None => {
                            fetch_packument(&client, name, &mut index, &mut missing_from_registry)?;
                        }
                    }
                }
            }
        }
        let resolution = resolve_graph(importers, workspace_versions, &index);
        let mut missing: Vec<String> = resolution
            .skipped
            .iter()
            .filter(|skipped| {
                matches!(
                    skipped.reason,
                    SkippedReason::UnknownPackage | SkippedReason::OptionalNotSatisfiable
                )
            })
            .map(|skipped| skipped.name.clone())
            .chain(
                resolution
                    .peer_requests
                    .iter()
                    .map(|request| request.name.clone()),
            )
            .filter(|name| !missing_from_registry.contains(name))
            .filter(|name| fetched.insert(name.clone()))
            .collect();
        missing.sort();
        missing.dedup();
        if missing.is_empty() {
            break resolution;
        }
        for name in missing {
            let scope_client = scoped_client(&name, npmrc, &mut scoped_clients);
            match scope_client {
                Some(scope_client) => {
                    fetch_packument(scope_client, &name, &mut index, &mut missing_from_registry)?
                }
                None => fetch_packument(&client, &name, &mut index, &mut missing_from_registry)?,
            }
        }
    };
    report.skipped.extend(resolution.skipped.clone());
    report
        .peer_requests
        .extend(resolution.peer_requests.clone());
    Ok((resolution, index))
}

#[cfg(feature = "registry")]
fn scoped_client<'a>(
    name: &str,
    npmrc: &Npmrc,
    scoped_clients: &'a mut BTreeMap<String, RegistryClient>,
) -> Option<&'a RegistryClient> {
    let scope = name.split('/').next()?;
    if !scope.starts_with('@') {
        return None;
    }
    let url = npmrc.registry_for(name)?;
    Some(
        scoped_clients
            .entry(scope.to_string())
            .or_insert_with(|| RegistryClient::new(url)),
    )
}

#[cfg(feature = "registry")]
fn fetch_packument(
    client: &RegistryClient,
    name: &str,
    index: &mut RegistryIndex,
    missing_from_registry: &mut BTreeSet<String>,
) -> Result<(), InstallError> {
    match client.packument_index(name) {
        Ok(packument_index) => {
            index.extend(packument_index);
            Ok(())
        }
        Err(RegistryError::Status { status: 404, .. }) => {
            missing_from_registry.insert(name.to_string());
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

fn resolve_offline(
    project: &Path,
    dependencies: &[(String, String)],
    report: &mut InstallReport,
) -> Result<(Resolution, RegistryIndex), InstallError> {
    let raw = fs::read_to_string(project.join("pnpm-lock.yaml"))
        .map_err(|_| InstallError::OfflineNeedsLockfile)?;
    let lockfile = parse_lockfile(&raw)?;
    let mut resolution = Resolution::default();
    for key in lockfile.packages.keys() {
        if let Some((name, version)) = split_instance_key(key) {
            resolution
                .packages
                .insert((name.to_string(), version.to_string()));
        }
    }
    for key in lockfile.snapshots.keys() {
        if let Some((name, version)) = split_instance_key(key) {
            resolution
                .instance_keys
                .insert(format!("{name}@{version}"), key.clone());
        }
    }
    for (key, snapshot) in &lockfile.snapshots {
        if let Some((name, version)) = split_instance_key(key) {
            resolution
                .edges
                .insert(format!("{name}@{version}"), snapshot.dependencies.clone());
        }
    }
    let importer = lockfile.importers.get(".").cloned().unwrap_or_default();
    let mut root_edges: BTreeMap<String, String> = BTreeMap::new();
    for (name, entry) in importer
        .dependencies
        .iter()
        .chain(importer.dev_dependencies.iter())
    {
        if let Some(version) = &entry.version
            && !version.contains(':')
        {
            let plain_version = version.split('(').next().unwrap_or(version);
            root_edges.insert(name.clone(), plain_version.to_string());
        }
    }
    resolution
        .edges
        .insert(String::from("."), root_edges.clone());
    for (name, specifier) in dependencies {
        if !root_edges.contains_key(name) {
            report.skipped.push(Skipped {
                name: name.clone(),
                range: specifier.clone(),
                reason: SkippedReason::UnknownPackage,
            });
        }
    }
    Ok((resolution, RegistryIndex::default()))
}

fn split_instance_key(key: &str) -> Option<(&str, &str)> {
    let base = key.split('(').next().unwrap_or(key);
    let index = base.rfind('@')?;
    if index == 0 {
        return None;
    }
    Some((&base[..index], &base[index + 1..]))
}

fn manifest_path(manifests_dir: &Path, name: &str, version: &str) -> PathBuf {
    let safe_name = name.replace('/', "_");
    manifests_dir.join(format!("{safe_name}@{version}.json"))
}

#[cfg(feature = "registry")]
fn save_manifest(
    manifests_dir: &Path,
    name: &str,
    version: &str,
    manifest: &PackageManifest,
) -> Result<(), InstallError> {
    fs::write(
        manifest_path(manifests_dir, name, version),
        manifest.to_json(),
    )?;
    Ok(())
}

fn load_manifest(
    manifests_dir: &Path,
    name: &str,
    version: &str,
) -> Result<PackageManifest, InstallError> {
    let path = manifest_path(manifests_dir, name, version);
    let raw = fs::read_to_string(&path).map_err(|_| InstallError::MissingManifest {
        name: name.to_string(),
        version: version.to_string(),
    })?;
    Ok(PackageManifest::from_json(&raw)?)
}

fn read_package_json(real_dir: &Path) -> Result<PackageJson, InstallError> {
    let raw = fs::read_to_string(real_dir.join("package.json"))?;
    Ok(PackageJson::parse(&raw)?)
}

fn build_lockfile(resolution: &Resolution, index: &RegistryIndex) -> Lockfile {
    let mut lockfile = Lockfile {
        lockfile_version: LOCKFILE_VERSION.to_string(),
        ..Lockfile::default()
    };
    let mut records: BTreeMap<String, PackageRecord> = BTreeMap::new();
    let mut snapshots: BTreeMap<String, SnapshotRecord> = BTreeMap::new();
    for (name, version) in &resolution.packages {
        let plain = format!("{name}@{version}");
        let integrity = index
            .entry(name, version)
            .and_then(|entry| entry.integrity.clone())
            .unwrap_or_default();
        records.insert(
            plain.clone(),
            PackageRecord {
                resolution: ResolutionInfo { integrity },
            },
        );
        let mut snapshot = SnapshotRecord::default();
        if let Some(context_edges) = resolution.edges.get(&plain) {
            snapshot.dependencies = context_edges.clone();
        }
        let snapshot_key = resolution
            .instance_keys
            .get(&plain)
            .cloned()
            .unwrap_or_else(|| plain.clone());
        snapshots.insert(snapshot_key, snapshot);
    }
    lockfile.packages = records;
    lockfile.snapshots = snapshots;
    lockfile.settings = Some(Settings {
        auto_install_peers: true,
        exclude_links_from_lockfile: false,
    });
    lockfile
}

fn importer_entry(
    production: &[(String, String)],
    dev: &[(String, String)],
    optional: &[(String, String)],
    locals: &BTreeMap<String, LocalDependency>,
    root_edges: &BTreeMap<String, String>,
    index: &RegistryIndex,
) -> ImporterEntry {
    let mut entry = ImporterEntry::default();
    for (name, specifier) in production {
        let version = match locals.get(name) {
            Some(local) => Some(match local.protocol.as_str() {
                "workspace" => format!("link:{}", local.relative),
                other => format!("{other}:{}", local.relative),
            }),
            None => importer_version_for(name, specifier, root_edges, &BTreeMap::new(), index),
        };
        entry.dependencies.insert(
            name.clone(),
            DependencyEntry::new(specifier.clone(), version),
        );
    }
    for (name, specifier) in dev {
        if locals.contains_key(name) {
            continue;
        }
        let version = importer_version_for(name, specifier, root_edges, &BTreeMap::new(), index);
        entry.dev_dependencies.insert(
            name.clone(),
            DependencyEntry::new(specifier.clone(), version),
        );
    }
    for (name, specifier) in optional {
        let version = importer_version_for(name, specifier, root_edges, &BTreeMap::new(), index);
        entry.optional_dependencies.insert(
            name.clone(),
            DependencyEntry::new(specifier.clone(), version),
        );
    }
    entry
}

fn importer_version_for(
    dep_name: &str,
    specifier: &str,
    context_edges: &BTreeMap<String, String>,
    workspace_relatives: &BTreeMap<String, String>,
    index: &RegistryIndex,
) -> Option<String> {
    if is_local_range(specifier) {
        return workspace_relatives
            .get(dep_name)
            .map(|relative| format!("link:{relative}"));
    }
    let version = context_edges.get(dep_name).cloned()?;
    let mut suffix = String::new();
    if let Some(entry) = index.entry(dep_name, &version) {
        for peer in entry.peer_dependencies.keys() {
            if let Some(peer_version) = context_edges.get(peer) {
                suffix.push_str(&format!("({peer}@{peer_version})"));
            }
        }
    }
    Some(format!("{version}{suffix}"))
}

fn sorted_unique(dependencies: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut seen = BTreeSet::new();
    let mut unique = Vec::new();
    for (name, range) in dependencies {
        if seen.insert(name.clone()) {
            unique.push((name, range));
        }
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_instance_key_strips_peer_suffixes() {
        assert_eq!(
            split_instance_key("react@18.2.0"),
            Some(("react", "18.2.0"))
        );
        assert_eq!(
            split_instance_key("@scope/pkg@1.2.3(react@18.2.0)"),
            Some(("@scope/pkg", "1.2.3"))
        );
        assert_eq!(split_instance_key("no-version-here"), None);
    }

    #[test]
    fn topological_order_installs_dependencies_first() {
        let mut resolution = Resolution::default();
        resolution
            .packages
            .insert((String::from("app"), String::from("1.0.0")));
        resolution
            .packages
            .insert((String::from("lib"), String::from("2.0.0")));
        resolution
            .packages
            .insert((String::from("lib-dep"), String::from("1.1.0")));
        resolution.edges.insert(
            String::from("app@1.0.0"),
            BTreeMap::from([(String::from("lib"), String::from("2.0.0"))]),
        );
        resolution.edges.insert(
            String::from("lib@2.0.0"),
            BTreeMap::from([(String::from("lib-dep"), String::from("1.1.0"))]),
        );
        let order = topological_install_order(&resolution);
        let position_of = |name: &str| {
            order
                .iter()
                .position(|(n, _)| n == name)
                .expect("instance present in order")
        };
        assert!(
            position_of("lib-dep") < position_of("lib"),
            "lib-dep installs before lib"
        );
        assert!(
            position_of("lib") < position_of("app"),
            "lib installs before app"
        );
    }

    #[cfg(feature = "registry")]
    #[test]
    fn scoped_client_uses_the_npmrc_registry_for_its_scope() {
        let mut npmrc = Npmrc::default();
        npmrc.scoped_registries.insert(
            String::from("@reo"),
            String::from("https://nexus.reo.ru/repository/npm-hosted/"),
        );
        let mut clients = BTreeMap::new();
        let client = scoped_client("@reo/ymaps-types", &npmrc, &mut clients).unwrap();
        assert_eq!(
            client.base(),
            "https://nexus.reo.ru/repository/npm-hosted",
            "trailing slashes are trimmed like for the default registry"
        );
        assert!(scoped_client("lodash", &npmrc, &mut clients).is_none());
    }

    #[cfg(feature = "registry")]
    struct MockRegistry {
        listener: std::net::TcpListener,
    }

    #[cfg(feature = "registry")]
    impl MockRegistry {
        fn new() -> Self {
            Self {
                listener: std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
            }
        }

        fn url(&self) -> String {
            format!("http://{}", self.listener.local_addr().unwrap())
        }

        fn serve(
            self,
            packuments: Vec<(String, serde_json::Value)>,
            tarballs: Vec<(String, Vec<u8>)>,
        ) {
            std::thread::spawn(move || {
                let listener = self.listener;
                'outer: loop {
                    let Ok((mut stream, _)) = listener.accept() else {
                        return;
                    };
                    let mut buffer = Vec::new();
                    let mut byte = [0u8; 1];
                    loop {
                        match stream.read(&mut byte) {
                            Ok(0) => break,
                            Ok(_) => {
                                buffer.push(byte[0]);
                                if buffer.ends_with(b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let request = String::from_utf8_lossy(&buffer).to_string();
                    let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
                    let mut response: Option<(u16, String, Vec<u8>)> = None;
                    for (name, packument) in &packuments {
                        let encoded = name.replace('/', "%2F");
                        if path == format!("/{encoded}") || path == format!("/{name}") {
                            response = Some((
                                200,
                                String::from("application/json"),
                                serde_json::to_vec(packument).unwrap(),
                            ));
                            break;
                        }
                    }
                    if response.is_none() {
                        for (suffix, body) in &tarballs {
                            if path == format!("/{suffix}") {
                                response =
                                    Some((200, String::from("application/x-tgz"), body.clone()));
                                break;
                            }
                        }
                    }
                    let Some((status, content_type, body)) = response else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        continue 'outer;
                    };
                    let head = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
            });
        }
    }

    #[cfg(feature = "registry")]
    use std::io::{Read as _, Write as _};

    #[cfg(feature = "registry")]
    fn build_tgz(files: &[(&str, &str)]) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use tar::Builder;
        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut builder = Builder::new(encoder);
        for (path, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("package/{path}"), content.as_bytes())
                .unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    fn temp_project(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pnpm-guru-install-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[cfg(feature = "registry")]
    #[test]
    fn installs_two_packages_from_mock_registry() {
        let registry = MockRegistry::new();
        let base = registry.url();
        let tgz_a = build_tgz(&[
            (
                "package.json",
                r#"{"name":"alpha","version":"1.0.0","dependencies":{"beta":"^2.0.0"},"bin":{"alpha":"run.js"}}"#,
            ),
            ("run.js", "#!/usr/bin/env node\nconsole.log('a')\n"),
            ("index.js", "module.exports = 1\n"),
        ]);
        let tgz_b = build_tgz(&[
            ("package.json", r#"{"name":"beta","version":"2.1.0"}"#),
            ("index.js", "module.exports = 2\n"),
        ]);
        let integrity_a = crate::tarball::ssri_sha512(&tgz_a);
        let integrity_b = crate::tarball::ssri_sha512(&tgz_b);
        let packuments = vec![
            (
                String::from("alpha"),
                serde_json::json!({"versions": {"1.0.0": {"dependencies": {"beta": "^2.0.0"}, "dist": {
                    "integrity": integrity_a,
                    "tarball": format!("{base}/alpha-1.0.0.tgz")
                }}}}),
            ),
            (
                String::from("beta"),
                serde_json::json!({"versions": {"2.1.0": {"dist": {
                    "integrity": integrity_b,
                    "tarball": format!("{base}/beta-2.1.0.tgz")
                }}}}),
            ),
        ];
        registry.serve(
            packuments,
            vec![
                (String::from("alpha-1.0.0.tgz"), tgz_a),
                (String::from("beta-2.1.0.tgz"), tgz_b),
            ],
        );

        let project = temp_project("mock");
        write(
            &project.join("package.json"),
            r#"{"name":"app","version":"0.1.0","dependencies":{"alpha":"^1.0.0"}}"#,
        );

        let options = InstallOptions {
            registry: base,
            ..InstallOptions::default()
        };
        let report = install(&project, &options).unwrap();

        assert_eq!(report.installed.len(), 2);
        let alpha = report.installed.iter().find(|p| p.name == "alpha").unwrap();
        assert_eq!(alpha.version, "1.0.0");
        assert_eq!(alpha.bins, vec!["alpha".to_string()]);
        let beta = report.installed.iter().find(|p| p.name == "beta").unwrap();
        assert_eq!(beta.version, "2.1.0");

        let alias = project.join("node_modules").join("alpha");
        let entry = fs::read_to_string(alias.join("run.js")).unwrap();
        assert!(entry.contains("console.log('a')"));
        let real = project
            .join("node_modules")
            .join(".pnpm")
            .join("alpha@1.0.0")
            .join("node_modules")
            .join("alpha")
            .join("index.js");
        assert!(real.is_file());
        assert!(project.join("node_modules").join(".bin").exists());

        let lockfile = fs::read_to_string(project.join("pnpm-lock.yaml")).unwrap();
        assert!(lockfile.contains("lockfileVersion: '9.0'"));
        assert!(lockfile.contains("alpha@1.0.0"));
        assert!(lockfile.contains("beta@2.1.0"));

        let _ = fs::remove_dir_all(&project);
    }

    #[cfg(feature = "registry")]
    #[test]
    fn offline_reinstall_uses_store_and_manifests() {
        let registry = MockRegistry::new();
        let base = registry.url();
        let tgz = build_tgz(&[
            ("package.json", r#"{"name":"solo","version":"3.0.0"}"#),
            ("index.js", "module.exports = 3\n"),
        ]);
        let integrity = crate::tarball::ssri_sha512(&tgz);
        let packuments = vec![(
            String::from("solo"),
            serde_json::json!({"versions": {"3.0.0": {"dist": {
                "integrity": integrity,
                "tarball": format!("{base}/solo-3.0.0.tgz")
            }}}}),
        )];
        registry.serve(packuments, vec![(String::from("solo-3.0.0.tgz"), tgz)]);
        let project = temp_project("offline");
        write(
            &project.join("package.json"),
            r#"{"name":"app","dependencies":{"solo":"^3.0.0"}}"#,
        );
        let online = InstallOptions {
            registry: base.clone(),
            ..InstallOptions::default()
        };
        install(&project, &online).unwrap();

        let offline = InstallOptions {
            registry: base,
            offline: true,
            ..InstallOptions::default()
        };
        let report = install(&project, &offline).unwrap();
        assert_eq!(report.installed.len(), 1);
        assert_eq!(report.installed[0].name, "solo");
        let real = project
            .join("node_modules")
            .join(".pnpm")
            .join("solo@3.0.0")
            .join("node_modules")
            .join("solo")
            .join("index.js");
        assert!(real.is_file());
        let _ = fs::remove_dir_all(&project);
    }

    #[test]
    fn offline_without_lockfile_fails() {
        let project = temp_project("nolock");
        write(
            &project.join("package.json"),
            r#"{"name":"app","dependencies":{"solo":"^3.0.0"}}"#,
        );
        let options = InstallOptions {
            offline: true,
            ..InstallOptions::default()
        };
        let error = install(&project, &options).unwrap_err();
        assert!(matches!(error, InstallError::OfflineNeedsLockfile));
        let _ = fs::remove_dir_all(&project);
    }
}
