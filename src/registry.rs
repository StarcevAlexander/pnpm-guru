//! In-memory packument indexes and registry response parsing.
use node_semver::Version;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// One published version of a package as recorded in a packument.
#[derive(Debug, Clone, PartialEq)]
pub struct PackageEntry {
    /// The parsed semver version.
    pub version: Version,
    /// Direct dependencies declared by this version.
    pub dependencies: BTreeMap<String, String>,
    /// Optional dependencies declared by this version.
    pub optional_dependencies: BTreeMap<String, String>,
    /// Peer dependencies declared by this version.
    pub peer_dependencies: BTreeMap<String, String>,
    /// Peer names marked optional via `peerDependenciesMeta`.
    pub optional_peers: BTreeSet<String>,
    /// SSRI integrity of the tarball, when the registry provides one.
    pub integrity: Option<String>,
    /// Registry-relative tarball URL, when the registry provides one.
    pub tarball: Option<String>,
}

/// An in-memory packument index: package name to versions to entries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RegistryIndex {
    pub(crate) packages: BTreeMap<String, BTreeMap<String, PackageEntry>>,
}

impl RegistryIndex {
    /// Builds an index from the flat test form `{name: {version: {...}}}`
    /// with snake_case dependency keys.
    pub fn from_json(value: &Value) -> RegistryIndex {
        let mut packages: BTreeMap<String, BTreeMap<String, PackageEntry>> = BTreeMap::new();
        if let Some(root) = value.as_object() {
            for (name, versions) in root {
                let version_map = packages.entry(name.clone()).or_default();
                if let Some(version_map_src) = versions.as_object() {
                    for (version_raw, meta) in version_map_src {
                        let Ok(version) = Version::parse(version_raw) else {
                            continue;
                        };
                        let mut entry = PackageEntry {
                            version: version.clone(),
                            dependencies: BTreeMap::new(),
                            optional_dependencies: BTreeMap::new(),
                            peer_dependencies: BTreeMap::new(),
                            optional_peers: BTreeSet::new(),
                            integrity: None,
                            tarball: None,
                        };
                        if let Some(meta_obj) = meta.as_object() {
                            for key in
                                ["dependencies", "optional_dependencies", "peer_dependencies"]
                            {
                                if let Some(deps) = meta_obj.get(key).and_then(|d| d.as_object()) {
                                    let target = match key {
                                        "dependencies" => &mut entry.dependencies,
                                        "optional_dependencies" => &mut entry.optional_dependencies,
                                        _ => &mut entry.peer_dependencies,
                                    };
                                    for (dep_name, dep_range) in deps {
                                        if let Some(range) = dep_range.as_str() {
                                            target.insert(dep_name.clone(), range.to_string());
                                        }
                                    }
                                }
                            }
                            if let Some(peers_meta) = meta_obj
                                .get("peer_dependencies_meta")
                                .and_then(|d| d.as_object())
                            {
                                for (peer_name, meta_value) in peers_meta {
                                    let optional = meta_value
                                        .get("optional")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false);
                                    if optional {
                                        entry.optional_peers.insert(peer_name.clone());
                                    }
                                }
                            }
                        }
                        version_map.insert(version_raw.clone(), entry);
                    }
                }
            }
        }
        RegistryIndex { packages }
    }

    /// All versions known for `name`, in registry insertion order.
    pub fn versions_of(&self, name: &str) -> Vec<&Version> {
        self.packages
            .get(name)
            .map(|versions| versions.values().map(|e| &e.version).collect())
            .unwrap_or_default()
    }

    /// The entry for one exact `name@version`, when known.
    pub fn entry(&self, name: &str, version: &str) -> Option<&PackageEntry> {
        self.packages.get(name)?.get(version)
    }

    /// `true` when no package is indexed at all.
    pub fn is_empty(&self) -> bool {
        self.packages.is_empty()
    }

    /// Number of distinct package names in the index.
    pub fn package_count(&self) -> usize {
        self.packages.len()
    }

    /// Merges `other` into `self`; entries from `other` win on collisions.
    pub fn extend(&mut self, other: RegistryIndex) {
        for (name, versions) in other.packages {
            let target = self.packages.entry(name).or_default();
            for (version, entry) in versions {
                target.insert(version, entry);
            }
        }
    }

    /// Builds an index from one registry packument response, reading
    /// camelCase npm fields (`peerDependencies`, `dist.integrity`, ...).
    pub fn from_packument(value: &Value, name: &str) -> RegistryIndex {
        let mut index = RegistryIndex::default();
        let Some(versions) = value.get("versions").and_then(Value::as_object) else {
            return index;
        };
        let mut parsed: BTreeMap<String, PackageEntry> = BTreeMap::new();
        for (version_raw, meta) in versions {
            let Ok(version) = Version::parse(version_raw) else {
                continue;
            };
            let mut entry = PackageEntry {
                version: version.clone(),
                dependencies: BTreeMap::new(),
                optional_dependencies: BTreeMap::new(),
                peer_dependencies: BTreeMap::new(),
                optional_peers: BTreeSet::new(),
                integrity: None,
                tarball: None,
            };
            if let Some(meta_obj) = meta.as_object() {
                for key in ["dependencies", "optionalDependencies", "peerDependencies"] {
                    if let Some(deps) = meta_obj.get(key).and_then(Value::as_object) {
                        let target = match key {
                            "dependencies" => &mut entry.dependencies,
                            "optionalDependencies" => &mut entry.optional_dependencies,
                            _ => &mut entry.peer_dependencies,
                        };
                        for (dep_name, dep_range) in deps {
                            if let Some(range) = dep_range.as_str() {
                                target.insert(dep_name.clone(), range.to_string());
                            }
                        }
                    }
                }
                if let Some(peers_meta) = meta_obj
                    .get("peerDependenciesMeta")
                    .and_then(Value::as_object)
                {
                    for (peer_name, meta_value) in peers_meta {
                        let optional = meta_value
                            .get("optional")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if optional {
                            entry.optional_peers.insert(peer_name.clone());
                        }
                    }
                }
                if let Some(dist) = meta_obj.get("dist").and_then(Value::as_object) {
                    entry.integrity = dist
                        .get("integrity")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    entry.tarball = dist
                        .get("tarball")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                }
            }
            parsed.insert(version_raw.clone(), entry);
        }
        index.packages.insert(name.to_string(), parsed);
        index
    }
}
