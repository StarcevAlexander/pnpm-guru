//! HTTP client for npm registry packuments and tarballs.

use crate::registry::RegistryIndex;
use serde_json::Value;

/// The official npm registry base URL.
pub const DEFAULT_REGISTRY: &str = "https://registry.npmjs.org";
const ABBREVIATED_ACCEPT: &str =
    "application/vnd.npm.install-v1+json; q=1.0, application/json; q=0.8, */*";

/// Errors produced by registry requests.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// The server answered with a non-200 status.
    #[error("http status {status} for {url}")]
    Status {
        /// The HTTP status code.
        status: u16,
        /// The URL that was requested.
        url: String,
    },
    /// The request failed at the transport level.
    #[error("network error for {url}: {source}")]
    Network {
        /// The URL that was requested.
        url: String,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The packument body does not have the expected shape.
    #[error("invalid packument for {name}: {problem}")]
    InvalidPackument {
        /// The package whose packument was rejected.
        name: String,
        /// What is wrong with it.
        problem: String,
    },
    /// The response body failed to deserialize.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

/// An HTTP client for the npm registry (packuments and tarballs).
///
/// Uses `ureq` with the platform TLS verifier and follows up to 10
/// redirects per request.
pub struct RegistryClient {
    base: String,
    agent: ureq::Agent,
}

impl RegistryClient {
    /// Builds a client for the registry at `base` (trailing slashes trimmed).
    pub fn new(base: impl Into<String>) -> Self {
        let base = base.into();
        let trimmed = base.trim_end_matches('/').to_string();
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let config = ureq::config::Config::builder()
            .tls_config(tls)
            .max_redirects(10)
            .timeout_global(Some(std::time::Duration::from_secs(REQUEST_TIMEOUT_SECS)))
            .timeout_connect(Some(std::time::Duration::from_secs(CONNECT_TIMEOUT_SECS)))
            .build();
        Self {
            base: trimmed,
            agent: ureq::Agent::new_with_config(config),
        }
    }

    /// The trimmed registry base URL.
    pub fn base(&self) -> &str {
        &self.base
    }

    fn package_url(&self, name: &str) -> String {
        let encoded = name.replace('/', "%2F");
        format!("{}/{}", self.base, encoded)
    }

    /// Fetches the (abbreviated where supported) packument JSON for `name`.
    /// Scoped names are percent-encoded automatically.
    pub fn packument(&self, name: &str) -> Result<Value, RegistryError> {
        let url = self.package_url(name);
        let body = self.fetch_bytes(&url, Some(ABBREVIATED_ACCEPT), PACKUMENT_BODY_LIMIT)?;
        Ok(serde_json::from_slice(&body)?)
    }

    /// Fetches the packument for `name` and converts it into a
    /// [`RegistryIndex`] entry set.
    pub fn packument_index(&self, name: &str) -> Result<RegistryIndex, RegistryError> {
        let packument = self.packument(name)?;
        if !packument.is_object() {
            return Err(RegistryError::InvalidPackument {
                name: name.to_string(),
                problem: String::from("response is not an object"),
            });
        }
        Ok(RegistryIndex::from_packument(&packument, name))
    }

    /// Downloads a tarball body from `url` (absolute, usually taken from a
    /// packument `dist.tarball`).
    pub fn tarball(&self, url: &str) -> Result<Vec<u8>, RegistryError> {
        self.fetch_bytes(url, None, TARBALL_BODY_LIMIT)
    }

    /// Performs one GET with the given `Accept` and body limit, retrying
    /// transient transport failures and retryable statuses (429, 5xx) with a
    /// short backoff before surfacing the last error.
    fn fetch_bytes(
        &self,
        url: &str,
        accept: Option<&str>,
        body_limit: u64,
    ) -> Result<Vec<u8>, RegistryError> {
        let mut attempt = 0usize;
        loop {
            let result = self.fetch_once(url, accept, body_limit);
            match result {
                Ok(bytes) => return Ok(bytes),
                Err(error) => {
                    let retryable = match &error {
                        RegistryError::Network { .. } => true,
                        RegistryError::Status { status, .. } => *status == 429 || *status >= 500,
                        _ => false,
                    };
                    if !retryable || attempt >= RETRY_DELAYS.len() {
                        return Err(error);
                    }
                    std::thread::sleep(RETRY_DELAYS[attempt]);
                    attempt += 1;
                }
            }
        }
    }

    fn fetch_once(
        &self,
        url: &str,
        accept: Option<&str>,
        body_limit: u64,
    ) -> Result<Vec<u8>, RegistryError> {
        let mut request = self.agent.get(url);
        if let Some(accept) = accept {
            request = request.header("Accept", accept);
        }
        let response = request
            .call()
            .map_err(|error| convert_ureq_error(url, error))?;
        let status = response.status();
        if status != 200 {
            return Err(RegistryError::Status {
                status: status.as_u16(),
                url: url.to_string(),
            });
        }
        response
            .into_body()
            .into_with_config()
            .limit(body_limit)
            .read_to_vec()
            .map_err(|error| convert_ureq_error(url, error))
    }
}

const TARBALL_BODY_LIMIT: u64 = 1024 * 1024 * 1024;
const PACKUMENT_BODY_LIMIT: u64 = 64 * 1024 * 1024;
const REQUEST_TIMEOUT_SECS: u64 = 600;
const CONNECT_TIMEOUT_SECS: u64 = 30;
const RETRY_DELAYS: [std::time::Duration; 2] = [
    std::time::Duration::from_secs(2),
    std::time::Duration::from_secs(5),
];

fn convert_ureq_error(url: &str, error: ureq::Error) -> RegistryError {
    match error {
        ureq::Error::StatusCode(status) => RegistryError::Status {
            status,
            url: url.to_string(),
        },
        ureq::Error::Io(source) => RegistryError::Network {
            url: url.to_string(),
            source,
        },
        other => RegistryError::Network {
            url: url.to_string(),
            source: std::io::Error::other(other.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};

    fn serve_once(responses: Vec<(u16, String, Vec<u8>)>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for (status, content_type, body) in responses {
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
                let response = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    #[test]
    fn packument_is_parsed_into_index() {
        let packument = serde_json::json!({
            "name": "tiny",
            "dist-tags": {"latest": "1.1.0"},
            "versions": {
                "1.0.0": {
                    "dependencies": {"lefty": "^1.0.0"},
                    "dist": {"integrity": "sha512-abc", "tarball": "http://x/tiny-1.0.0.tgz"}
                },
                "1.1.0": {
                    "optionalDependencies": {"opt": "~2.0.0"},
                    "peerDependencies": {"peer": "*"},
                    "dist": {"integrity": "sha512-def", "tarball": "http://x/tiny-1.1.0.tgz"}
                }
            }
        });
        let base = serve_once(vec![(
            200,
            String::from("application/json"),
            serde_json::to_vec(&packument).unwrap(),
        )]);
        let client = RegistryClient::new(base);
        let index = client.packument_index("tiny").unwrap();
        assert_eq!(index.package_count(), 1);
        let entry = index.entry("tiny", "1.0.0").unwrap();
        assert_eq!(entry.dependencies["lefty"], "^1.0.0");
        assert_eq!(entry.integrity.as_deref(), Some("sha512-abc"));
        assert_eq!(entry.tarball.as_deref(), Some("http://x/tiny-1.0.0.tgz"));
        let latest = index.entry("tiny", "1.1.0").unwrap();
        assert_eq!(latest.optional_dependencies["opt"], "~2.0.0");
        assert_eq!(latest.peer_dependencies["peer"], "*");
    }

    #[test]
    fn status_errors_are_reported() {
        let base = serve_once(vec![(404, String::from("text/plain"), b"nope".to_vec())]);
        let client = RegistryClient::new(base);
        let error = client.packument("missing").unwrap_err();
        assert!(error.to_string().contains("404"));
    }

    #[test]
    fn scoped_names_are_url_encoded() {
        let base = serve_once(vec![(
            200,
            String::from("application/json"),
            serde_json::to_vec(&serde_json::json!({"versions": {}})).unwrap(),
        )]);
        let client = RegistryClient::new(base);
        client.packument("@scope/pkg").unwrap();
    }
}
