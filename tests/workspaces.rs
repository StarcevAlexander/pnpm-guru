use pnpm_guru::{RegistryIndex, parse_lockfile, resolve_graph};
use serde_json::json;
use std::collections::BTreeMap;

fn resolve_root(
    dependencies: Vec<(String, String)>,
    workspaces: &BTreeMap<String, String>,
    index: &RegistryIndex,
) -> pnpm_guru::Resolution {
    let mut importers = BTreeMap::new();
    importers.insert(String::from("."), dependencies);
    resolve_graph(&importers, workspaces, index)
}

#[test]
fn workspace_deps_resolve_as_links() {
    let index = RegistryIndex::from_json(&json!({
        "express": {"4.18.2": {}}
    }));
    let root = vec![
        ("shared-utils".to_string(), "workspace:*".to_string()),
        ("express".to_string(), "^4.18.0".to_string()),
    ];
    let mut workspaces = BTreeMap::new();
    workspaces.insert("shared-utils".to_string(), "1.2.3".to_string());
    let resolution = resolve_root(root, &workspaces, &index);
    assert_eq!(resolution.workspace_links.len(), 1);
    assert_eq!(resolution.workspace_links[0].name, "shared-utils");
    assert_eq!(resolution.workspace_links[0].version, "1.2.3");
    assert_eq!(resolution.workspace_links[0].specifier, "*");
    assert_eq!(resolution.edges["."]["express"], "4.18.2");
    assert!(
        !resolution
            .packages
            .iter()
            .any(|(name, _)| name == "shared-utils")
    );
}

#[test]
fn unknown_workspace_name_is_skipped() {
    let index = RegistryIndex::from_json(&json!({}));
    let root = vec![("missing-ws".to_string(), "workspace:^1.0.0".to_string())];
    let mut workspaces = BTreeMap::new();
    workspaces.insert("other".to_string(), "1.0.0".to_string());
    let resolution = resolve_root(root, &workspaces, &index);
    assert!(resolution.workspace_links.is_empty());
    assert!(
        resolution
            .skipped
            .iter()
            .any(|s| s.reason == pnpm_guru::SkippedReason::WorkspaceProtocol)
    );
}

#[test]
fn registry_deps_still_resolve_alongside_workspaces() {
    let index = RegistryIndex::from_json(&json!({
        "express": {"4.18.2": {}},
        "accepts": {"1.3.8": {}}
    }));
    let root = vec![("express".to_string(), "^4.18.0".to_string())];
    let mut workspaces = BTreeMap::new();
    workspaces.insert("shared-utils".to_string(), "1.0.0".to_string());
    let resolution = resolve_root(root, &workspaces, &index);
    assert_eq!(resolution.edges["."]["express"], "4.18.2");
}

#[test]
fn lockfile_roundtrip_preserves_importers() {
    let yaml = "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n      express:\n        specifier: ^4.18.0\n        version: 4.18.2\n  packages/app:\n    dependencies:\n      shared:\n        specifier: workspace:*\n        version: link:../shared\n";
    let lockfile = parse_lockfile(yaml).unwrap();
    assert!(lockfile.importers.contains_key("."));
    assert!(lockfile.importers.contains_key("packages/app"));
    let root_dep = &lockfile.importers["."].dependencies["express"];
    assert_eq!(root_dep.specifier, "^4.18.0");
    let ws_dep = &lockfile.importers["packages/app"].dependencies["shared"];
    assert_eq!(ws_dep.version.as_deref(), Some("link:../shared"));
}
