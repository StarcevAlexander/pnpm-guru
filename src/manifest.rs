//! Store manifests: per-file inventories of unpacked packages.
use serde::{Deserialize, Serialize};

/// A single file of an unpacked package tracked in the store manifest.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ManifestFile {
    /// Path of the file relative to the package root.
    pub path: String,
    /// SHA-256 hash of the file content (the store blob key).
    pub hash: String,
    /// Size of the file content in bytes.
    pub size: u64,
}

/// The manifest of an unpacked package: identity plus the per-file inventory
/// needed to reassemble `node_modules` from the content-addressable store.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct PackageManifest {
    /// Package name from its `package.json`.
    pub name: String,
    /// Package version from its `package.json`.
    pub version: String,
    /// Every file the package ships, hashed and sized.
    pub files: Vec<ManifestFile>,
}

impl PackageManifest {
    /// Creates an empty manifest for `name` at `version` with no files yet.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            files: Vec::new(),
        }
    }

    /// Appends a file entry and returns the manifest for chaining.
    pub fn add_file(mut self, path: impl Into<String>, hash: impl Into<String>, size: u64) -> Self {
        self.files.push(ManifestFile {
            path: path.into(),
            hash: hash.into(),
            size,
        });
        self
    }

    /// Serializes the manifest to the JSON form stored next to the store.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| String::from("{}"))
    }

    /// Parses a manifest written by [`PackageManifest::to_json`].
    pub fn from_json(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(raw)
    }
}
