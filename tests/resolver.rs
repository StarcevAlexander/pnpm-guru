use pnpm_guru::{RegistryIndex, parse_version, resolve_graph, satisfies};
use serde_json::json;
use std::collections::BTreeMap;

fn fixture_registry() -> RegistryIndex {
    let registry = json!({
        "express": {
            "4.16.4": {"dependencies": {"accepts": "~1.3.5"}},
            "4.17.1": {"dependencies": {"accepts": "~1.3.7"}},
            "4.18.2": {"dependencies": {"accepts": "~1.3.8"}}
        },
        "accepts": {
            "1.3.7": {"dependencies": {"mime": "1.4.1"}},
            "1.3.8": {}
        },
        "mime": {"1.4.1": {}},
        "left-pad": {"1.0.0": {}},
        "cyclic-a": {"1.0.0": {"dependencies": {"cyclic-b": "1.0.0"}}},
        "cyclic-b": {"1.0.0": {"dependencies": {"cyclic-a": "1.0.0"}}}
    });
    RegistryIndex::from_json(&registry)
}

fn resolve_roots(dependencies: &[(&str, &str)], index: &RegistryIndex) -> pnpm_guru::Resolution {
    let mut importers = BTreeMap::new();
    importers.insert(
        String::from("."),
        dependencies
            .iter()
            .map(|(name, range)| (name.to_string(), range.to_string()))
            .collect(),
    );
    resolve_graph(&importers, &BTreeMap::new(), index)
}

#[test]
fn registry_index_parses_versions_and_dependencies() {
    let index = fixture_registry();
    let versions = index.versions_of("express");
    assert_eq!(versions.len(), 3);
    let entry = index.entry("express", "4.17.1").unwrap();
    assert_eq!(entry.dependencies["accepts"], "~1.3.7");
}

#[test]
fn semver_ranges_filter_versions() {
    let version = parse_version("4.17.1").unwrap();
    assert!(satisfies(&version, "^4.17.0"));
    assert!(!satisfies(&version, "^4.18.0"));
}

#[test]
fn resolve_picks_highest_satisfying_and_pulls_transitives() {
    let index = fixture_registry();
    let resolution = resolve_roots(&[("express", "^4.16.0")], &index);
    assert_eq!(resolution.edges["."]["express"], "4.18.2");
    assert_eq!(resolution.edges["express@4.18.2"]["accepts"], "1.3.8");
    assert!(resolution.skipped.is_empty());
}

#[test]
fn transitives_follow_the_resolved_version_not_the_root_range() {
    let index = fixture_registry();
    let resolution = resolve_roots(&[("express", "~4.17.1")], &index);
    assert_eq!(resolution.edges["."]["express"], "4.17.1");
    assert_eq!(resolution.edges["express@4.17.1"]["accepts"], "1.3.8");
}

#[test]
fn unknown_package_is_skipped() {
    let index = fixture_registry();
    let resolution = resolve_roots(&[("ghost", "^1.0.0")], &index);
    assert!(resolution.packages.is_empty());
    assert_eq!(resolution.skipped[0].name, "ghost");
    assert!(matches!(
        resolution.skipped[0].reason,
        pnpm_guru::SkippedReason::UnknownPackage
    ));
}

#[test]
fn unsatisfiable_range_is_skipped() {
    let index = fixture_registry();
    let resolution = resolve_roots(&[("express", "^5.0.0")], &index);
    assert!(resolution.packages.is_empty());
    assert_eq!(resolution.skipped.len(), 1);
    assert!(matches!(
        resolution.skipped[0].reason,
        pnpm_guru::SkippedReason::NoMatchingVersion
    ));
}

#[test]
fn dependency_cycles_terminate() {
    let index = fixture_registry();
    let resolution = resolve_roots(&[("cyclic-a", "1.0.0")], &index);
    assert_eq!(resolution.packages.len(), 2);
    assert!(
        resolution
            .packages
            .contains(&("cyclic-a".to_string(), "1.0.0".to_string()))
    );
    assert!(
        resolution
            .packages
            .contains(&("cyclic-b".to_string(), "1.0.0".to_string()))
    );
}

#[test]
fn workspace_protocol_is_skipped_without_bindings() {
    let index = fixture_registry();
    let resolution = resolve_roots(&[("my-lib", "workspace:*")], &index);
    assert!(
        resolution
            .skipped
            .iter()
            .any(|s| s.reason == pnpm_guru::SkippedReason::WorkspaceProtocol)
    );
}

#[test]
fn workspace_protocol_binds_when_versions_are_supplied() {
    let index = fixture_registry();
    let mut importers = BTreeMap::new();
    importers.insert(
        String::from("."),
        vec![(String::from("my-lib"), String::from("workspace:*"))],
    );
    let mut workspaces = BTreeMap::new();
    workspaces.insert(String::from("my-lib"), String::from("2.1.0"));
    let resolution = resolve_graph(&importers, &workspaces, &index);
    assert!(resolution.skipped.is_empty());
    assert_eq!(resolution.workspace_links.len(), 1);
    assert_eq!(resolution.workspace_links[0].version, "2.1.0");
}

#[test]
fn peer_requests_are_collected_and_auto_installed_by_range() {
    let registry = json!({
        "plugin-host": {
            "1.0.0": {"peer_dependencies": {"react": "^18.0.0"}}
        },
        "react": {"17.0.2": {}, "18.2.0": {}, "19.0.0": {}}
    });
    let index = RegistryIndex::from_json(&registry);
    let resolution = resolve_roots(&[("plugin-host", "1.0.0")], &index);
    assert_eq!(resolution.peer_requests.len(), 1);
    assert_eq!(resolution.peer_requests[0].name, "react");
    assert_eq!(resolution.peer_requests[0].required_by, "plugin-host@1.0.0");
    assert_eq!(
        resolution.edges["plugin-host@1.0.0"]["react"], "18.2.0",
        "auto-installed peer follows its range, not the latest version"
    );
    assert!(
        resolution
            .packages
            .contains(&("react".to_string(), "18.2.0".to_string()))
    );
}

#[test]
fn optional_peers_are_recorded_but_never_installed() {
    let registry = json!({
        "plugin-host": {
            "1.0.0": {
                "peer_dependencies": {"react": "^18.0.0"},
                "peer_dependencies_meta": {"react": {"optional": true}}
            }
        },
        "react": {"18.2.0": {}}
    });
    let index = RegistryIndex::from_json(&registry);
    let resolution = resolve_roots(&[("plugin-host", "1.0.0")], &index);
    assert_eq!(resolution.peer_requests.len(), 1);
    assert!(
        !resolution.packages.iter().any(|(name, _)| name == "react"),
        "optional peers stay out of the graph even when the registry has them"
    );
    assert!(
        !resolution
            .edges
            .get("plugin-host@1.0.0")
            .is_some_and(|edges| edges.contains_key("react"))
    );
}

#[test]
fn conflicting_ranges_keep_parallel_versions() {
    let registry = json!({
        "app-core": {"1.0.0": {"dependencies": {"shared": "^1.0.0"}}},
        "app-ui": {"1.0.0": {"dependencies": {"shared": "^2.0.0"}}},
        "shared": {"1.5.0": {}, "2.5.0": {}}
    });
    let index = RegistryIndex::from_json(&registry);
    let resolution = resolve_roots(&[("app-core", "^1.0.0"), ("app-ui", "^1.0.0")], &index);
    assert!(
        resolution
            .packages
            .contains(&("shared".to_string(), "1.5.0".to_string())),
        "the ^1.0.0 request keeps its own version"
    );
    assert!(
        resolution
            .packages
            .contains(&("shared".to_string(), "2.5.0".to_string())),
        "the ^2.0.0 request keeps its own version in parallel"
    );
    assert_eq!(resolution.edges["app-core@1.0.0"]["shared"], "1.5.0");
    assert_eq!(resolution.edges["app-ui@1.0.0"]["shared"], "2.5.0");
}

#[test]
fn peer_suffixed_instance_keys_list_peers_sorted_by_name() {
    let registry = json!({
        "pkg": {
            "1.0.0": {"peer_dependencies": {"react": "^18.0.0", "left-pad": "*"}}
        },
        "react": {"18.2.0": {}},
        "left-pad": {"1.0.0": {}}
    });
    let index = RegistryIndex::from_json(&registry);
    let resolution = resolve_roots(&[("pkg", "1.0.0")], &index);
    assert_eq!(
        resolution.instance_keys["pkg@1.0.0"],
        "pkg@1.0.0(left-pad@1.0.0)(react@18.2.0)"
    );
}

#[test]
fn peer_suffixes_nest_the_peers_own_suffix() {
    let registry = json!({
        "animations": {"1.0.0": {"peer_dependencies": {"core": "^2.0.0"}}},
        "core": {"2.0.0": {"peer_dependencies": {"rxjs": "^3.0.0", "zone": "^4.0.0"}}},
        "rxjs": {"3.0.0": {}},
        "zone": {"4.0.0": {}}
    });
    let index = RegistryIndex::from_json(&registry);
    let resolution = resolve_roots(&[("animations", "1.0.0")], &index);
    assert_eq!(
        resolution.instance_keys["animations@1.0.0"],
        "animations@1.0.0(core@2.0.0(rxjs@3.0.0)(zone@4.0.0))"
    );
}

#[test]
fn mutual_peers_terminate_without_recursing_forever() {
    let registry = json!({
        "a": {"1.0.0": {"peer_dependencies": {"b": "^1.0.0"}}},
        "b": {"1.0.0": {"peer_dependencies": {"a": "^1.0.0"}}}
    });
    let index = RegistryIndex::from_json(&registry);
    let resolution = resolve_roots(&[("a", "1.0.0")], &index);
    assert!(resolution.instance_keys.contains_key("a@1.0.0"));
    assert!(resolution.instance_keys.contains_key("b@1.0.0"));
}

#[test]
fn plain_instances_have_plain_instance_keys() {
    let index = fixture_registry();
    let resolution = resolve_roots(&[("express", "^4.16.0")], &index);
    assert_eq!(resolution.instance_keys["express@4.18.2"], "express@4.18.2");
    assert_eq!(resolution.instance_keys["accepts@1.3.8"], "accepts@1.3.8");
}

#[test]
fn identical_ranges_share_one_version() {
    let registry = json!({
        "app-core": {"1.0.0": {"dependencies": {"shared": "^1.0.0"}}},
        "app-ui": {"1.0.0": {"dependencies": {"shared": "^1.2.0"}}},
        "shared": {"1.5.0": {}, "2.5.0": {}}
    });
    let index = RegistryIndex::from_json(&registry);
    let resolution = resolve_roots(&[("app-core", "^1.0.0"), ("app-ui", "^1.0.0")], &index);
    let shared_versions: Vec<_> = resolution
        .packages
        .iter()
        .filter(|(name, _)| name == "shared")
        .map(|(_, version)| version.as_str())
        .collect();
    assert_eq!(shared_versions, ["1.5.0"], "^1.0.0 and ^1.2.0 deduplicate");
}

#[test]
fn plain_ranges_never_pick_prereleases() {
    let registry = json!({
        "lib": {"1.2.3": {}, "2.0.0-rc.1": {}, "2.0.0-rc.2": {}, "1.9.0": {}}
    });
    let index = RegistryIndex::from_json(&registry);
    let resolution = resolve_roots(&[("lib", ">=1.0.0")], &index);
    assert_eq!(resolution.edges["."]["lib"], "1.9.0");
}

#[test]
fn or_ranges_reach_their_clauses() {
    let registry = json!({
        "lib": {"1.5.0": {}, "2.5.0": {}}
    });
    let index = RegistryIndex::from_json(&registry);
    let resolution = resolve_roots(&[("lib", "^1.0.0 || ^2.0.0")], &index);
    assert_eq!(resolution.edges["."]["lib"], "2.5.0");
}
