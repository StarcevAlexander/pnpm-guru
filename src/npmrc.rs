//! `.npmrc` parsing: the default registry and per-scope registry overrides.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Registry configuration merged from the user and project `.npmrc` files.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Npmrc {
    /// The default registry, when `registry=` is declared.
    pub default_registry: Option<String>,
    /// Scope (`@scope`) to registry base URL, from `@scope:registry=` lines.
    pub scoped_registries: BTreeMap<String, String>,
}

impl Npmrc {
    /// The registry base for `name`: the scope override when the name is
    /// scoped, otherwise the configured default.
    pub fn registry_for(&self, name: &str) -> Option<&str> {
        let scope = name.split('/').next()?;
        if scope.starts_with('@')
            && let Some(url) = self.scoped_registries.get(scope)
        {
            return Some(url);
        }
        self.default_registry.as_deref()
    }
}

/// Parses `.npmrc` content: `key=value` lines, `#` and `;` comments.
pub fn parse(content: &str) -> Npmrc {
    let mut config = Npmrc::default();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key == "registry" {
            config.default_registry = Some(value.to_string());
        } else if let Some(scope) = key.strip_suffix(":registry") {
            let scope = scope.trim();
            if scope.starts_with('@') && !scope.is_empty() {
                config
                    .scoped_registries
                    .insert(scope.to_string(), value.to_string());
            }
        }
    }
    config
}

/// Loads the configuration from the user `~/.npmrc` overlaid with the
/// project `.npmrc`; project values win.
pub fn load_for(project: &Path) -> Npmrc {
    let mut config = Npmrc::default();
    if let Some(home) = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        && let Ok(content) = fs::read_to_string(home.join(".npmrc"))
    {
        let user = parse(&content);
        config.default_registry = user.default_registry;
        config.scoped_registries = user.scoped_registries;
    }
    if let Ok(content) = fs::read_to_string(project.join(".npmrc")) {
        let project_config = parse(&content);
        if project_config.default_registry.is_some() {
            config.default_registry = project_config.default_registry;
        }
        for (scope, url) in project_config.scoped_registries {
            config.scoped_registries.insert(scope, url);
        }
    }
    config
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_scope_and_default_registries() {
        let config = parse(
            "# comment\n; also comment\nregistry=https://registry.npmjs.org\n@reo:registry=https://nexus.reo.ru/repository/npm-hosted/\n\nstrict-peer=false\n",
        );
        assert_eq!(
            config.default_registry.as_deref(),
            Some("https://registry.npmjs.org")
        );
        assert_eq!(
            config.scoped_registries.get("@reo").map(String::as_str),
            Some("https://nexus.reo.ru/repository/npm-hosted/")
        );
        assert!(!config.scoped_registries.is_empty());
    }

    #[test]
    fn registry_for_prefers_the_scope() {
        let config = Npmrc {
            default_registry: Some(String::from("https://registry.npmjs.org")),
            scoped_registries: BTreeMap::from([(
                String::from("@reo"),
                String::from("https://nexus.reo.ru/x/"),
            )]),
        };
        assert_eq!(
            config.registry_for("@reo/pkg"),
            Some("https://nexus.reo.ru/x/")
        );
        assert_eq!(
            config.registry_for("lodash"),
            Some("https://registry.npmjs.org")
        );
        assert_eq!(
            config.registry_for("@other/pkg"),
            Some("https://registry.npmjs.org")
        );
    }

    #[test]
    fn lines_without_equals_are_skipped() {
        let config = parse("just-a-key\nanother\n");
        assert!(config.default_registry.is_none());
        assert!(config.scoped_registries.is_empty());
    }
}
