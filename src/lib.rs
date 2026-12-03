#![deny(missing_docs)]
#![doc = include_str!("../README.md")]

pub mod bins;
#[cfg(feature = "registry")]
pub mod client;
pub mod install;
pub mod lifecycle;
pub mod lockfile;
pub mod manifest;
pub mod node_modules;
pub mod npmrc;
pub mod package;
pub mod registry;
pub mod resolution;
pub mod semver_ext;
pub mod store;
pub mod tarball;
pub mod workspaces;

pub use bins::{BinError, bin_entries, link_bins, link_context_bins};
#[cfg(feature = "registry")]
pub use client::{DEFAULT_REGISTRY, RegistryClient, RegistryError};
pub use install::{
    InstallError, InstallOptions, InstallReport, InstalledPackage, LocalPackage, PeerLink, install,
};
pub use lifecycle::{
    DEPENDENCY_LIFECYCLE_SCRIPTS, ScriptError, lifecycle_scripts, package_env, run_script,
    shell_command,
};
pub use lockfile::{
    DependencyEntry, ImporterEntry, LOCKFILE_VERSION, Lockfile, LockfileError, PackageRecord,
    ResolutionInfo, Settings, SnapshotRecord, parse_lockfile, write_lockfile,
};
pub use manifest::{ManifestFile, PackageManifest};
pub use node_modules::{AssembleError, AssembledPackage, assemble, create_alias, link_into};
pub use npmrc::{Npmrc, load_for, parse as parse_npmrc};
pub use package::PackageJson;
pub use registry::{PackageEntry, RegistryIndex};
pub use resolution::{
    PeerRequest, Resolution, Skipped, SkippedReason, WorkspaceLink, resolve_graph,
};
pub use semver_ext::{parse_range, parse_version, range_is_parsable, satisfies, satisfies_strict};
pub use store::{ContentStore, sha256_hex};
pub use tarball::{TarballError, UnpackedTarball, ssri_sha512, unpack_tarball};
pub use workspaces::{WorkspacePackage, discover, patterns_for_project};
