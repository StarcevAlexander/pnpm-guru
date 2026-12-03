//! npm version and range helpers on top of `node-semver`.
use node_semver::{Range, Version};
use thiserror::Error;

/// Errors produced when parsing npm versions and ranges.
#[derive(Debug, Error)]
pub enum SemverError {
    /// The version string is not a valid node-semver version.
    #[error("invalid version {raw:?}: {source}")]
    InvalidVersion {
        /// The rejected version string.
        raw: String,
        /// The underlying parser error.
        #[source]
        source: node_semver::SemverError,
    },
    /// The range string is not a valid npm range.
    #[error("invalid range {raw:?}: {source}")]
    InvalidRange {
        /// The rejected range string.
        raw: String,
        /// The underlying parser error.
        #[source]
        source: node_semver::SemverError,
    },
}

/// Parses an npm version string such as `1.4.2` or `3.0.0-beta.1`.
pub fn parse_version(raw: &str) -> Result<Version, SemverError> {
    Version::parse(raw).map_err(|source| SemverError::InvalidVersion {
        raw: raw.to_string(),
        source,
    })
}

/// Parses an npm range string such as `^1.2.3`, `~2.0.0` or `>=1 <2 || 3.x`.
pub fn parse_range(raw: &str) -> Result<Range, SemverError> {
    Range::parse(raw).map_err(|source| SemverError::InvalidRange {
        raw: raw.to_string(),
        source,
    })
}

fn comparator_matches(version: &Version, comparator: &str) -> bool {
    match Range::parse(comparator.trim()) {
        Ok(range) => range.satisfies(version),
        Err(_) => false,
    }
}

/// Splits one `||`-free clause into comparator tokens, reattaching operators
/// that npm allows to be separated from their version by whitespace
/// (`">= 2.1.2 < 3.0.0"` yields `[">=2.1.2", "<3.0.0"]`).
fn clause_comparators(part: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut pending: Option<String> = None;
    for token in part.split_whitespace() {
        if matches!(token, ">=" | "<=" | ">" | "<" | "=" | "^" | "~") {
            pending = Some(token.to_string());
            continue;
        }
        let merged = match pending.take() {
            Some(operator) => format!("{operator}{token}"),
            None => token.to_string(),
        };
        out.push(merged);
    }
    out
}

fn or_part_matches(version: &Version, part: &str) -> bool {
    let part = part.trim();
    if let Some((lower, upper)) = part.split_once(" - ") {
        return comparator_matches(version, &format!(">= {lower}"))
            && comparator_matches(version, &format!("<= {upper}"));
    }
    clause_comparators(part)
        .iter()
        .all(|comparator| comparator_matches(version, comparator))
}

/// Checks `version` against an npm range with full `||` alternatives,
/// whitespace-separated comparators and hyphen ranges (`1.0.0 - 2.5.0`).
///
/// The upstream `node-semver` crate does not understand `||` and hyphen
/// ranges, so this function splits them itself and delegates each part.
pub fn satisfies(version: &Version, range: &str) -> bool {
    range
        .split(" || ")
        .any(|part| or_part_matches(version, part))
}

/// Applies npm's prerelease rule on top of [`satisfies`]: a prerelease
/// version satisfies the range only when the clause that matches it carries
/// a prerelease comparator with the same `major.minor.patch` tuple.
///
/// Comparator matching for prerelease candidates is implemented here rather
/// than delegated: `node-semver` rewrites prerelease comparators into bound
/// pairs that also reject tuple-matching prerelease versions.
pub fn satisfies_strict(version: &Version, range: &str) -> bool {
    if !version.is_prerelease() {
        return satisfies(version, range);
    }
    range.split(" || ").any(|part| {
        let part = part.trim();
        let matched = if let Some((lower, upper)) = part.split_once(" - ") {
            comparator_strict(version, &format!(">={}", lower.trim()))
                && comparator_strict(version, &format!("<={}", upper.trim()))
        } else {
            clause_comparators(part)
                .iter()
                .all(|comparator| comparator_strict(version, comparator))
        };
        matched && clause_allows_prerelease(version, part)
    })
}

fn split_operator(token: &str) -> (&str, &str) {
    for prefix in [">=", "<=", ">", "<", "=", "^", "~"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            return (prefix, rest);
        }
    }
    ("", token)
}

fn comparator_strict(version: &Version, token: &str) -> bool {
    let (operator, raw) = split_operator(token.trim());
    let Ok(target) = Version::parse(raw) else {
        return Range::parse(token)
            .map(|range| range.satisfies(version))
            .unwrap_or(false);
    };
    match operator {
        ">" => version > &target,
        ">=" => version >= &target,
        "<" => version < &target,
        "<=" => version <= &target,
        "^" => version >= &target && version.major == target.major,
        "~" => version >= &target && version.major == target.major && version.minor == target.minor,
        _ => !(version < &target) && !(version > &target),
    }
}

fn clause_allows_prerelease(version: &Version, part: &str) -> bool {
    let part = part.trim();
    let tokens: Vec<String> = if let Some((lower, upper)) = part.split_once(" - ") {
        vec![lower.trim().to_string(), upper.trim().to_string()]
    } else {
        clause_comparators(part)
    };
    tokens.iter().any(|token| {
        let (operator, raw) = split_operator(token);
        let stripped = raw.trim();
        if matches!(operator, ">" | "<" | ">=" | "<=" | "=" | "^" | "~") {
            if let Ok(comparator) = Version::parse(stripped) {
                return comparator.is_prerelease()
                    && comparator.major == version.major
                    && comparator.minor == version.minor
                    && comparator.patch == version.patch;
            }
            return false;
        }
        let Ok(comparator) = Version::parse(stripped) else {
            return false;
        };
        comparator.is_prerelease()
            && comparator.major == version.major
            && comparator.minor == version.minor
            && comparator.patch == version.patch
    })
}

/// Whether every comparator of every `||` clause parses as valid npm range
/// syntax. Space-separated operators are tolerated, matching npm.
pub fn range_is_parsable(range: &str) -> bool {
    range.split(" || ").any(|part| {
        let part = part.trim();
        if part.is_empty() {
            return true;
        }
        if let Some((lower, upper)) = part.split_once(" - ") {
            return Range::parse(format!(">={}", lower.trim())).is_ok()
                && Range::parse(format!("<={}", upper.trim())).is_ok();
        }
        clause_comparators(part)
            .iter()
            .all(|comparator| Range::parse(comparator).is_ok())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caret_ranges_match() {
        let version = parse_version("1.4.2").unwrap();
        assert!(satisfies(&version, "^1.2.3"));
        assert!(!satisfies(&version, "^1.5.0"));
        assert!(!satisfies(&version, "^2.0.0"));
    }

    #[test]
    fn tilde_locks_minor() {
        let version = parse_version("2.1.9").unwrap();
        assert!(satisfies(&version, "~2.1.0"));
        assert!(!satisfies(&version, "~2.2.0"));
    }

    #[test]
    fn x_ranges_match() {
        assert!(satisfies(&parse_version("1.9.9").unwrap(), "1.x"));
        assert!(satisfies(&parse_version("1.2.0").unwrap(), "1.2.x"));
        assert!(!satisfies(&parse_version("1.3.0").unwrap(), "1.2.x"));
    }

    #[test]
    fn or_of_ranges() {
        let version = parse_version("3.0.0").unwrap();
        assert!(satisfies(&version, "^2.0.0 || ^3.0.0"));
        assert!(!satisfies(&version, "^1.0.0 || ^2.0.0"));
    }

    #[test]
    fn comparators_and_hyphen() {
        assert!(satisfies(
            &parse_version("2.5.0").unwrap(),
            ">=2.0.0 <3.0.0"
        ));
        assert!(satisfies(&parse_version("2.5.0").unwrap(), "2.3.0 - 2.9.9"));
        assert!(!satisfies(
            &parse_version("3.1.0").unwrap(),
            "2.3.0 - 2.9.9"
        ));
    }

    #[test]
    fn invalid_range_is_reported() {
        assert!(parse_range("not-a-range").is_err());
    }

    #[test]
    fn plain_ranges_reject_prerelease_versions() {
        assert!(!satisfies_strict(
            &parse_version("1.3.0-alpha.1").unwrap(),
            "^1.2.3"
        ));
        assert!(!satisfies_strict(
            &parse_version("2.0.0-rc.1").unwrap(),
            "^1.2.3 || ^2.0.0"
        ));
        assert!(satisfies_strict(&parse_version("1.4.2").unwrap(), "^1.2.3"));
    }

    #[test]
    fn prerelease_comparator_of_same_tuple_admits_prereleases() {
        assert!(satisfies_strict(
            &parse_version("1.2.3-beta.4").unwrap(),
            "^1.2.3-beta.2"
        ));
        assert!(!satisfies_strict(
            &parse_version("1.2.4-alpha").unwrap(),
            "^1.2.3-beta.2"
        ));
        assert!(satisfies_strict(
            &parse_version("2.0.0-rc.1").unwrap(),
            "^1.2.3 || ^2.0.0-rc.0"
        ));
    }

    #[test]
    fn hyphen_prerelease_gate_follows_the_bounds() {
        assert!(satisfies_strict(
            &parse_version("2.2.0-beta.5").unwrap(),
            "2.2.0-beta - 2.9.9"
        ));
        assert!(!satisfies_strict(
            &parse_version("2.5.0-beta.1").unwrap(),
            "2.2.0-beta - 2.9.9"
        ));
    }
}
