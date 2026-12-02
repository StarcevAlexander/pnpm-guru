//! The content-addressable blob store.
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// Content-addressable storage errors.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The supplied hash is not 64 lowercase-or-uppercase hex characters.
    #[error("invalid hash {raw:?}: expected 64 hex characters")]
    InvalidHash {
        /// The rejected hash string.
        raw: String,
    },
    /// A stored blob does not hash back to the requested hash.
    #[error("integrity mismatch for {expected}: got {actual}")]
    IntegrityMismatch {
        /// The hash the blob was stored under.
        expected: String,
        /// The hash the blob content actually produced.
        actual: String,
    },
    /// Underlying filesystem failure.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Computes the lowercase hex SHA-256 digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

fn is_valid_hash(raw: &str) -> bool {
    raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit())
}

/// A content-addressable blob store backed by the filesystem.
///
/// Blobs live under `<root>/files/<first-two-hash-chars>/<hash>` and are
/// deduplicated: writing the same content twice stores it once.
pub struct ContentStore {
    root: PathBuf,
}

impl ContentStore {
    /// Creates a store rooted at `root`, creating no directories until first use.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Directory that holds the sharded blob files.
    pub fn files_dir(&self) -> PathBuf {
        self.root.join("files")
    }

    fn path_for(&self, hash: &str) -> Result<PathBuf, StoreError> {
        if !is_valid_hash(hash) {
            return Err(StoreError::InvalidHash {
                raw: hash.to_string(),
            });
        }
        Ok(self.files_dir().join(&hash[..2]).join(hash))
    }

    /// Returns `true` when a blob with this hash is present in the store.
    pub fn has(&self, hash: &str) -> bool {
        self.path_for(hash).map(|p| p.is_file()).unwrap_or(false)
    }

    /// Stores `data` and returns its SHA-256 hash. Writing content that is
    /// already stored is a no-op.
    pub fn put_bytes(&self, data: &[u8]) -> Result<String, StoreError> {
        let hash = sha256_hex(data);
        let target = self.path_for(&hash)?;
        if !target.exists() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, data)?;
        }
        Ok(hash)
    }

    /// Reads `source` from disk and stores its bytes, returning the hash.
    pub fn put_file(&self, source: &Path) -> Result<String, StoreError> {
        let data = fs::read(source)?;
        self.put_bytes(&data)
    }

    /// Reads a blob by hash, verifying the content hashes back to it.
    pub fn read(&self, hash: &str) -> Result<Vec<u8>, StoreError> {
        let path = self.path_for(hash)?;
        let data = fs::read(path)?;
        let actual = sha256_hex(&data);
        if actual != hash {
            return Err(StoreError::IntegrityMismatch {
                expected: hash.to_string(),
                actual,
            });
        }
        Ok(data)
    }

    /// Verifies a blob exists and hashes back to its key without returning it.
    pub fn verify(&self, hash: &str) -> Result<(), StoreError> {
        let path = self.path_for(hash)?;
        if !path.is_file() {
            return Err(StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("store file {hash} missing"),
            )));
        }
        let data = fs::read(path)?;
        let actual = sha256_hex(&data);
        if actual != hash {
            return Err(StoreError::IntegrityMismatch {
                expected: hash.to_string(),
                actual,
            });
        }
        Ok(())
    }
}

/// Hard-links `source` to `target`, falling back to a full copy when the
/// filesystem refuses the link. No-op when `target` already exists.
pub fn hard_link_or_copy(source: &Path, target: &Path) -> std::io::Result<()> {
    if target.exists() {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::hard_link(source, target) {
        Ok(()) => Ok(()),
        Err(_) => fs::copy(source, target).map(|_| ()),
    }
}
