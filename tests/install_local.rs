#![cfg(feature = "registry")]

use pnpm_guru::{InstallOptions, install};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

fn temp_project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pnpm-guru-local-{tag}-{}", std::process::id()));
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

#[test]
fn workspace_deps_link_into_pnpm_layout() {
    let project = temp_project("ws");
    write(
        &project.join("package.json"),
        r#"{"name":"monorepo","version":"1.0.0","private":true,
            "workspaces":["libs/*"],
            "dependencies":{"shared-utils":"workspace:*","app-core":"workspace:*"}}"#,
    );
    write(
        &project.join("libs/shared-utils/package.json"),
        r#"{"name":"shared-utils","version":"1.2.3",
            "peerDependencies":{"app-core":"workspace:*"}}"#,
    );
    write(
        &project.join("libs/shared-utils/index.js"),
        "module.exports = 'shared'\n",
    );
    write(
        &project.join("libs/app-core/package.json"),
        r#"{"name":"app-core","version":"2.0.0"}"#,
    );
    write(
        &project.join("libs/app-core/core.js"),
        "module.exports = 'core'\n",
    );

    let options = InstallOptions::default();
    let report = install(&project, &options).unwrap();

    assert_eq!(report.local_packages.len(), 2);
    assert!(
        report
            .local_packages
            .iter()
            .any(|p| p.name == "shared-utils"
                && p.protocol == "workspace"
                && p.source == "libs/shared-utils")
    );

    let alias = project.join("node_modules").join("shared-utils");
    assert!(alias.exists());
    let via_alias = fs::read_to_string(alias.join("index.js")).unwrap();
    assert!(via_alias.contains("'shared'"));

    let real = project
        .join("node_modules")
        .join(".pnpm")
        .join("shared-utils@1.2.3")
        .join("node_modules")
        .join("shared-utils")
        .join("index.js");
    assert!(real.exists());

    let peer_link = project
        .join("node_modules")
        .join(".pnpm")
        .join("shared-utils@1.2.3")
        .join("node_modules")
        .join("app-core")
        .join("core.js");
    assert!(peer_link.exists());

    let linked = report
        .peer_links
        .iter()
        .find(|link| link.package == "shared-utils")
        .unwrap();
    assert_eq!(linked.peer, "app-core");
    assert_eq!(linked.peer_version, "2.0.0");

    let lockfile = fs::read_to_string(project.join("pnpm-lock.yaml")).unwrap();
    assert!(lockfile.contains("workspace:*"));
    assert!(lockfile.contains("link:libs/shared-utils"));
    assert!(lockfile.contains("link:libs/app-core"));

    let _ = fs::remove_dir_all(&project);
}

#[test]
fn workspace_specifier_mismatch_is_skipped() {
    let project = temp_project("ws-mismatch");
    write(
        &project.join("package.json"),
        r#"{"name":"monorepo","dependencies":{"shared-utils":"workspace:^9.0.0"},"workspaces":["libs/*"]}"#,
    );
    write(
        &project.join("libs/shared-utils/package.json"),
        r#"{"name":"shared-utils","version":"1.2.3"}"#,
    );

    let report = install(&project, &InstallOptions::default()).unwrap();
    assert!(report.local_packages.is_empty());
    assert!(report.skipped.iter().any(
        |s| s.name == "shared-utils" && s.reason == pnpm_guru::SkippedReason::NoMatchingVersion
    ));
    let _ = fs::remove_dir_all(&project);
}

#[test]
fn file_and_link_dependencies_install_locally() {
    let project = temp_project("filelink");
    write(
        &project.join("package.json"),
        r#"{"name":"app","dependencies":{"packed-lib":"file:vendor/packed-lib","linked-lib":"link:vendor/linked-lib"}}"#,
    );
    write(
        &project.join("vendor/packed-lib/package.json"),
        r#"{"name":"packed-lib","version":"3.1.0"}"#,
    );
    write(
        &project.join("vendor/packed-lib/index.js"),
        "module.exports = 'packed'\n",
    );
    write(
        &project.join("vendor/linked-lib/package.json"),
        r#"{"name":"linked-lib","version":"0.4.0"}"#,
    );
    write(
        &project.join("vendor/linked-lib/index.js"),
        "module.exports = 'linked'\n",
    );

    let report = install(&project, &InstallOptions::default()).unwrap();
    assert_eq!(report.local_packages.len(), 2);
    let file_pkg = report
        .local_packages
        .iter()
        .find(|p| p.name == "packed-lib")
        .unwrap();
    assert_eq!(file_pkg.protocol, "file");
    let file_pkg = report
        .local_packages
        .iter()
        .find(|p| p.name == "linked-lib")
        .unwrap();
    assert_eq!(file_pkg.protocol, "link");

    let file_real = project
        .join("node_modules")
        .join(".pnpm")
        .join("packed-lib@3.1.0")
        .join("node_modules")
        .join("packed-lib")
        .join("index.js");
    assert!(file_real.exists());
    let via_alias = fs::read_to_string(
        project
            .join("node_modules")
            .join("packed-lib")
            .join("index.js"),
    )
    .unwrap();
    assert!(via_alias.contains("'packed'"));

    let linked_alias = project.join("node_modules").join("linked-lib");
    assert!(linked_alias.exists());
    let via_link = fs::read_to_string(linked_alias.join("index.js")).unwrap();
    assert!(via_link.contains("'linked'"));

    let lockfile = fs::read_to_string(project.join("pnpm-lock.yaml")).unwrap();
    assert!(lockfile.contains("file:vendor/packed-lib"));
    assert!(lockfile.contains("link:vendor/linked-lib"));

    let _ = fs::remove_dir_all(&project);
}

struct MockRegistry {
    listener: std::net::TcpListener,
}

impl MockRegistry {
    fn new() -> Self {
        Self {
            listener: std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.listener.local_addr().unwrap())
    }

    fn serve(self, packuments: Vec<(String, serde_json::Value)>, tarballs: Vec<(String, Vec<u8>)>) {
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
                let mut response: Option<(String, Vec<u8>)> = None;
                for (name, packument) in &packuments {
                    let encoded = name.replace('/', "%2F");
                    if path == format!("/{encoded}") || path == format!("/{name}") {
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

#[test]
fn peer_dependency_is_linked_and_reported() {
    let registry = MockRegistry::new();
    let base = registry.url();
    let tgz_alpha = build_tgz(&[
        (
            "package.json",
            r#"{"name":"alpha","version":"1.0.0","peerDependencies":{"beta":"^2.0.0"}}"#,
        ),
        ("index.js", "module.exports = require('beta')\n"),
    ]);
    let tgz_beta = build_tgz(&[
        ("package.json", r#"{"name":"beta","version":"2.1.0"}"#),
        ("index.js", "module.exports = 2\n"),
    ]);
    let integrity_alpha = pnpm_guru::ssri_sha512(&tgz_alpha);
    let integrity_beta = pnpm_guru::ssri_sha512(&tgz_beta);
    registry.serve(
        vec![
            (
                String::from("alpha"),
                serde_json::json!({"versions": {"1.0.0": {"peerDependencies": {"beta": "^2.0.0"}, "dist": {
                    "integrity": integrity_alpha,
                    "tarball": format!("{base}/alpha-1.0.0.tgz")
                }}}}),
            ),
            (
                String::from("beta"),
                serde_json::json!({"versions": {"2.1.0": {"dist": {
                    "integrity": integrity_beta,
                    "tarball": format!("{base}/beta-2.1.0.tgz")
                }}}}),
            ),
        ],
        vec![
            (String::from("alpha-1.0.0.tgz"), tgz_alpha),
            (String::from("beta-2.1.0.tgz"), tgz_beta),
        ],
    );

    let project = temp_project("peer");
    write(
        &project.join("package.json"),
        r#"{"name":"app","dependencies":{"alpha":"^1.0.0","beta":"^2.0.0"}}"#,
    );
    let options = InstallOptions {
        registry: base.clone(),
        ..InstallOptions::default()
    };
    let report = install(&project, &options).unwrap();

    let link = report
        .peer_links
        .iter()
        .find(|l| l.package == "alpha")
        .unwrap();
    assert_eq!(link.peer, "beta");
    assert_eq!(link.peer_version, "2.1.0");

    let peer_in_pnpm = project
        .join("node_modules")
        .join(".pnpm")
        .join("alpha@1.0.0(beta@2.1.0)")
        .join("node_modules")
        .join("beta")
        .join("index.js");
    assert!(peer_in_pnpm.exists());

    let _ = fs::remove_dir_all(&project);
}

#[test]
fn missing_peer_is_auto_installed_like_pnpm_eight() {
    let registry = MockRegistry::new();
    let base = registry.url();
    let tgz_alpha = build_tgz(&[
        (
            "package.json",
            r#"{"name":"alpha","version":"1.0.0","peerDependencies":{"beta":"^2.0.0"}}"#,
        ),
        ("index.js", "module.exports = require('beta')\n"),
    ]);
    let tgz_beta = build_tgz(&[
        ("package.json", r#"{"name":"beta","version":"2.1.0"}"#),
        ("index.js", "module.exports = 2\n"),
    ]);
    let integrity_alpha = pnpm_guru::ssri_sha512(&tgz_alpha);
    let integrity_beta = pnpm_guru::ssri_sha512(&tgz_beta);
    registry.serve(
        vec![
            (
                String::from("alpha"),
                serde_json::json!({"versions": {"1.0.0": {"peerDependencies": {"beta": "^2.0.0"}, "dist": {
                    "integrity": integrity_alpha,
                    "tarball": format!("{base}/alpha-1.0.0.tgz")
                }}}}),
            ),
            (
                String::from("beta"),
                serde_json::json!({"versions": {"2.1.0": {"dist": {
                    "integrity": integrity_beta,
                    "tarball": format!("{base}/beta-2.1.0.tgz")
                }}}}),
            ),
        ],
        vec![
            (String::from("alpha-1.0.0.tgz"), tgz_alpha),
            (String::from("beta-2.1.0.tgz"), tgz_beta),
        ],
    );

    let project = temp_project("autopeer");
    write(
        &project.join("package.json"),
        r#"{"name":"app","dependencies":{"alpha":"^1.0.0"}}"#,
    );
    let options = InstallOptions {
        registry: base,
        ..InstallOptions::default()
    };
    let report = install(&project, &options).unwrap();

    let beta = report
        .installed
        .iter()
        .find(|p| p.name == "beta")
        .unwrap_or_else(|| panic!("beta should be auto-installed as a peer"));
    assert_eq!(beta.version, "2.1.0");

    let peer_in_pnpm = project
        .join("node_modules")
        .join(".pnpm")
        .join("alpha@1.0.0(beta@2.1.0)")
        .join("node_modules")
        .join("beta")
        .join("index.js");
    assert!(peer_in_pnpm.exists());

    let alias = project.join("node_modules").join("beta").join("index.js");
    assert!(alias.exists());

    let lockfile = fs::read_to_string(project.join("pnpm-lock.yaml")).unwrap();
    assert!(lockfile.contains("beta@2.1.0"));

    let _ = fs::remove_dir_all(&project);
}
