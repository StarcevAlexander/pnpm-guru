//! `pnpm-lock.yaml` (version 9.0) reading and writing.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The lockfile format version this engine reads and writes.
pub const LOCKFILE_VERSION: &str = "9.0";

/// A parsed `pnpm-lock.yaml` (version 9.0).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lockfile {
    /// The format version, always [`LOCKFILE_VERSION`] for this engine.
    #[serde(rename = "lockfileVersion")]
    pub lockfile_version: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    /// Per-project dependency snapshots, keyed by project path (`.` for the root).
    pub importers: BTreeMap<String, ImporterEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    /// Registry packages required by the graph, keyed as `name@version`.
    pub packages: BTreeMap<String, PackageRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    /// Peer-joined dependency views, keyed as `name@version`.
    pub snapshots: BTreeMap<String, SnapshotRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Resolution settings the lockfile was produced with.
    pub settings: Option<Settings>,
}

/// The resolution settings recorded next to the lockfile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// Peer dependencies are installed automatically.
    pub auto_install_peers: bool,
    /// Links are excluded from the lockfile.
    pub exclude_links_from_lockfile: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
/// The recorded dependencies of one workspace project (an "importer").
#[serde(rename_all = "camelCase", default)]
pub struct ImporterEntry {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    /// Production dependencies.
    pub dependencies: BTreeMap<String, DependencyEntry>,
    /// Dev dependencies.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dev_dependencies: BTreeMap<String, DependencyEntry>,
    /// Optional dependencies.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub optional_dependencies: BTreeMap<String, DependencyEntry>,
}

/// One dependency as recorded for an importer: requested range plus the
/// version (or `link:`/`file:` target) that satisfies it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DependencyEntry {
    /// The range declared in `package.json`.
    pub specifier: String,
    /// The resolved version, or `link:<path>` / `file:<path>` for local deps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

impl DependencyEntry {
    /// Builds an entry from a specifier and an optional resolved version.
    pub fn new(specifier: impl Into<String>, version: Option<String>) -> Self {
        Self {
            specifier: specifier.into(),
            version,
        }
    }
}

/// The registry record of one package: how its tarball is verified.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackageRecord {
    /// Tarball resolution details (currently the SSRI integrity).
    pub resolution: ResolutionInfo,
}

/// The SSRI integrity string of a package tarball.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolutionInfo {
    /// Integrity in `sha512-<base64>` form, as published by the registry.
    pub integrity: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
/// The peer-joined dependency view of one package.
#[serde(default)]
pub struct SnapshotRecord {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    /// Direct dependencies mapped to resolved versions.
    pub dependencies: BTreeMap<String, String>,
}

/// Errors produced while reading a lockfile.
#[derive(Debug, thiserror::Error)]
pub enum LockfileError {
    /// The YAML itself failed to deserialize.
    #[error("yaml error: {0}")]
    Yaml(#[from] serde_yaml::Error),
    /// The lockfile declares a format version other than 9.0.
    #[error("unsupported lockfileVersion {0:?}, expected 9.0")]
    UnsupportedVersion(String),
}

/// Parses a `pnpm-lock.yaml` string, rejecting unsupported format versions.
pub fn parse_lockfile(yaml: &str) -> Result<Lockfile, LockfileError> {
    let lockfile: Lockfile = serde_yaml::from_str(yaml)?;
    if lockfile.lockfile_version != LOCKFILE_VERSION {
        return Err(LockfileError::UnsupportedVersion(lockfile.lockfile_version));
    }
    Ok(lockfile)
}

/// Serializes a lockfile back to `pnpm-lock.yaml` YAML.
pub fn write_lockfile(lockfile: &Lockfile) -> Result<String, LockfileError> {
    Ok(serde_yaml::to_string(lockfile)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_roundtrip_keeps_specifiers() {
        let yaml = "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n      express:\n        specifier: ^4.18.0\n        version: 4.18.2\n";
        let lockfile = parse_lockfile(yaml).unwrap();
        assert_eq!(lockfile.lockfile_version, "9.0");
        let dep = &lockfile.importers["."].dependencies["express"];
        assert_eq!(dep.specifier, "^4.18.0");
        assert_eq!(dep.version.as_deref(), Some("4.18.2"));
    }

    #[test]
    fn unsupported_version_rejected() {
        let err = parse_lockfile("lockfileVersion: '6.0'").unwrap_err();
        assert!(err.to_string().contains("unsupported"));
    }

    #[test]
    fn write_produces_yaml() {
        let lockfile = Lockfile {
            lockfile_version: LOCKFILE_VERSION.to_string(),
            ..Lockfile::default()
        };
        let written = write_lockfile(&lockfile).unwrap();
        assert!(written.contains("lockfileVersion: '9.0'"));
    }
}
