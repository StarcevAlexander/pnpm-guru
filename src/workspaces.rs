//! Workspace discovery: `pnpm-workspace.yaml` and npm workspaces.
use crate::package::PackageJson;
use std::path::{Path, PathBuf};

/// One package found among the workspace patterns.
#[derive(Clone, Debug)]
pub struct WorkspacePackage {
    /// The package name from its manifest.
    pub name: String,
    /// The package version (defaults to `0.0.0`).
    pub version: String,
    /// Absolute path of the package directory.
    pub dir: PathBuf,
    /// The parsed `package.json` of the package.
    pub package_json: PackageJson,
}

/// Workspace patterns for a project directory: `pnpm-workspace.yaml` is the
/// primary source (pnpm's primary format), npm `workspaces` in `package.json`
/// is the fallback. Returns an empty list when neither declares workspaces.
pub fn patterns_for_project(project_dir: &Path) -> Vec<String> {
    if let Ok(raw) = std::fs::read_to_string(project_dir.join("pnpm-workspace.yaml"))
        && let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(&raw)
        && let Some(list) = value.get("packages").and_then(|p| p.as_sequence())
    {
        let patterns: Vec<String> = list
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect();
        if !patterns.is_empty() {
            return patterns;
        }
    }
    match std::fs::read_to_string(project_dir.join("package.json")) {
        Ok(raw) => PackageJson::parse(&raw)
            .ok()
            .and_then(|package| package.workspaces)
            .map(|workspaces| workspaces.patterns())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Expands glob-ish `patterns` (exact names, `prefix*`, `*suffix`, `*`) under
/// `root_dir` into workspace packages with a parseable `package.json`.
pub fn discover(root_dir: &Path, patterns: &[String]) -> Vec<WorkspacePackage> {
    let mut out = Vec::new();
    for pattern in patterns {
        let pattern_path = root_dir.join(pattern);
        let Some(parent) = pattern_path.parent() else {
            continue;
        };
        let Some(leaf) = pattern_path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(parent) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let Some(dirname) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !leaf_matches(leaf, dirname) {
                continue;
            }
            let manifest_path = dir.join("package.json");
            let Ok(raw) = fs_read(&manifest_path) else {
                continue;
            };
            let Ok(package) = PackageJson::parse(&raw) else {
                continue;
            };
            let Some(name) = package.name.clone() else {
                continue;
            };
            let version = package.version.clone().unwrap_or_else(|| "0.0.0".into());
            out.push(WorkspacePackage {
                name,
                version,
                dir: dir.clone(),
                package_json: package,
            });
        }
    }
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out.dedup_by(|a, b| a.dir == b.dir);
    out
}

fn fs_read(path: &Path) -> std::io::Result<String> {
    std::fs::read_to_string(path)
}

fn leaf_matches(glob: &str, name: &str) -> bool {
    if glob == "*" {
        return true;
    }
    if let Some(prefix) = glob.strip_suffix('*') {
        return name.starts_with(prefix);
    }
    if let Some(suffix) = glob.strip_prefix('*') {
        return name.ends_with(suffix);
    }
    name == glob
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaf_matcher_variants() {
        assert!(leaf_matches("*", "anything"));
        assert!(leaf_matches("pkg-*", "pkg-core"));
        assert!(!leaf_matches("pkg-*", "other"));
        assert!(leaf_matches("exact", "exact"));
        assert!(!leaf_matches("exact", "other"));
    }
}
