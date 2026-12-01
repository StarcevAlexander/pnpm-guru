#![cfg(feature = "registry")]

use pnpm_guru::{InstallOptions, install, parse_lockfile};
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::thread;

fn fixture_dir(parts: &[&str]) -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    dir.push("tests");
    dir.push("fixtures");
    for part in parts {
        dir.push(part);
    }
    dir
}

fn temp_project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pnpm-guru-conf-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_fixture(source: &Path, target: &Path, skip: &[&str]) {
    copy_recursive(source, target, skip);
}

fn copy_recursive(source: &Path, target: &Path, skip: &[&str]) {
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().to_string();
        if skip.contains(&name.as_str()) {
            continue;
        }
        let target_path = target.join(&name);
        if entry.file_type().unwrap().is_dir() {
            fs::create_dir_all(&target_path).unwrap();
            copy_recursive(&entry.path(), &target_path, skip);
        } else {
            fs::copy(entry.path(), target_path).unwrap();
        }
    }
}

struct MockRegistry {
    listener: TcpListener,
}

impl MockRegistry {
    fn new() -> Self {
        Self {
            listener: TcpListener::bind("127.0.0.1:0").unwrap(),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.listener.local_addr().unwrap())
    }

    fn serve(self, packuments: Vec<(String, serde_json::Value)>, tarballs: Vec<(String, Vec<u8>)>) {
        thread::spawn(move || {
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
                let mut response: Option<(String, Vec<u8>)> = None;
                for (name, packument) in &packuments {
                    if path == format!("/{name}") {
                        response = Some((
                            String::from("application/json"),
                            serde_json::to_vec(packument).unwrap(),
                        ));
                        break;
                    }
                }
                if response.is_none() {
                    for (suffix, body) in &tarballs {
                        if path == format!("/{suffix}") {
                            response = Some((String::from("application/x-tgz"), body.clone()));
                            break;
                        }
                    }
                }
                let Some((content_type, body)) = response else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue 'outer;
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
    }
}

fn tarball_bytes(name: &str) -> Vec<u8> {
    fs::read(fixture_dir(&["tarballs", name])).unwrap()
}

fn packuments_from_live_lockfile(base: &str) -> Vec<(String, serde_json::Value)> {
    let live = parse_lockfile(
        &fs::read_to_string(fixture_dir(&["conformance", "simple", "pnpm-lock.yaml"])).unwrap(),
    )
    .unwrap();
    let integrity_of = |key: &str| -> String { live.packages[key].resolution.integrity.clone() };
    vec![
        (
            String::from("is-odd"),
            serde_json::json!({"versions": {"3.0.1": {
                "dependencies": {"is-number": "^6.0.0"},
                "dist": {
                    "integrity": integrity_of("is-odd@3.0.1"),
                    "tarball": format!("{base}/is-odd-3.0.1.tgz")
                }
            }}}),
        ),
        (
            String::from("is-number"),
            serde_json::json!({"versions": {"6.0.0": {
                "dist": {
                    "integrity": integrity_of("is-number@6.0.0"),
                    "tarball": format!("{base}/is-number-6.0.0.tgz")
                }
            }}}),
        ),
    ]
}

fn install_with_live_tarballs(project: &Path) {
    let registry = MockRegistry::new();
    let registry_url = registry.url();
    let tarballs = vec![
        (
            String::from("is-odd-3.0.1.tgz"),
            tarball_bytes("is-odd-3.0.1.tgz"),
        ),
        (
            String::from("is-number-6.0.0.tgz"),
            tarball_bytes("is-number-6.0.0.tgz"),
        ),
    ];
    registry.serve(packuments_from_live_lockfile(&registry_url), tarballs);
    let options = InstallOptions {
        registry: registry_url,
        ..InstallOptions::default()
    };
    install(project, &options).unwrap();
}

fn collect_paths(node_modules: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    collect_prefixed(node_modules, node_modules, &mut out);
    out.retain(|path| !path.starts_with(".pnpm-guru/"));
    out
}

fn collect_prefixed(dir: &Path, root: &Path, out: &mut BTreeSet<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let relative = entry
            .path()
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR_STR, "/");
        if entry.file_type().unwrap().is_symlink() {
            out.insert(relative);
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            collect_prefixed(&entry.path(), root, out);
        } else {
            out.insert(relative);
        }
    }
}

fn live_paths() -> BTreeSet<String> {
    let raw = fs::read_to_string(fixture_dir(&["conformance", "simple", "paths.json"])).unwrap();
    let list: Vec<String> = serde_json::from_str(&raw).unwrap();
    list.into_iter()
        .filter(|path| path != ".modules.yaml" && path != ".pnpm-workspace-state-v1.json")
        .collect()
}

#[test]
fn simple_install_lockfile_matches_live_pnpm() {
    let project = temp_project("lock");
    copy_fixture(
        &fixture_dir(&["conformance", "simple"]),
        &project,
        &["pnpm-lock.yaml", "node_modules", "paths.json"],
    );
    install_with_live_tarballs(&project);

    let live = parse_lockfile(
        &fs::read_to_string(fixture_dir(&["conformance", "simple", "pnpm-lock.yaml"])).unwrap(),
    )
    .unwrap();
    let ours =
        parse_lockfile(&fs::read_to_string(project.join("pnpm-lock.yaml")).unwrap()).unwrap();
    assert_eq!(
        ours, live,
        "our pnpm-lock.yaml must match the live pnpm 10 output"
    );

    let _ = fs::remove_dir_all(&project);
}

#[test]
fn simple_install_layout_matches_live_pnpm() {
    let project = temp_project("layout");
    copy_fixture(
        &fixture_dir(&["conformance", "simple"]),
        &project,
        &["pnpm-lock.yaml", "node_modules", "paths.json"],
    );
    install_with_live_tarballs(&project);

    let ours = collect_paths(&project.join("node_modules"));
    let live = live_paths();
    let missing: Vec<String> = live.difference(&ours).cloned().collect();
    let extra: Vec<String> = ours.difference(&live).cloned().collect();
    assert!(
        missing.is_empty(),
        "paths missing vs live pnpm: {missing:?}"
    );
    assert!(extra.is_empty(), "unexpected paths vs live pnpm: {extra:?}");

    let _ = fs::remove_dir_all(&project);
}

#[test]
fn workspace_install_lockfile_matches_live_pnpm() {
    let project = temp_project("ws");
    copy_fixture(
        &fixture_dir(&["conformance", "workspace"]),
        &project,
        &["pnpm-lock.yaml"],
    );
    install_with_live_tarballs(&project);

    let live = parse_lockfile(
        &fs::read_to_string(fixture_dir(&["conformance", "workspace", "pnpm-lock.yaml"])).unwrap(),
    )
    .unwrap();
    let ours =
        parse_lockfile(&fs::read_to_string(project.join("pnpm-lock.yaml")).unwrap()).unwrap();
    assert_eq!(
        ours.importers, live.importers,
        "workspace importers must match live pnpm 10"
    );
    assert_eq!(
        ours.packages.keys().collect::<BTreeSet<_>>(),
        live.packages.keys().collect::<BTreeSet<_>>()
    );
    assert_eq!(ours.snapshots, live.snapshots);

    let _ = fs::remove_dir_all(&project);
}
