//! The forms a build arrives in: its key, the files it declares, and what it
//! requires of the launcher.
//!
//! A host adapter maps whatever its provider sent onto these types; core reads
//! nothing but them. `BuildKey` is opaque — validated for shape, never
//! interpreted — and `BuildPath` is relative by construction, because core
//! reaches a client directory through a held lease and a manifest may name a
//! location inside it and nothing outside it.
//!
//! `validate` is the gate an adapter cannot bypass: whatever its own JSON looked
//! like, a manifest core accepts has digests in the shape core can compare, one
//! declaration per path, no two paths that collide once case is folded, totals
//! that match the list they summarise, at least one file, and a loader and game
//! version that `modloader` accepts as a pair.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    build::{
        error::{BuildError, BuildResult},
        verify::canonical_bytes,
    },
    instance::model::InstanceId,
    java::policy::JavaPolicy,
    modloader::model::{LoaderKind, LoaderSpec},
    utils::files::hash_valid,
};

/// Which client build this is. Opaque to core: a provider's own name, checked
/// only for the characters a directory name and a database key can carry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BuildKey(String);

impl BuildKey {
    pub fn new(value: impl Into<String>) -> BuildResult<Self> {
        let value = value.into();
        if !valid_key(&value) {
            return Err(invalid(format!(
                "build key {value:?} is not 1-64 characters of [A-Za-z0-9._-]"
            )));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BuildKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A file or folder inside one client directory, relative to that directory.
/// Absolute paths, drive letters, `\`, `..`, `.` and empty segments are refused:
/// they are the ways a manifest would name something core is not allowed to
/// reach. Case-fold collisions are not a `BuildPath` question — two paths that
/// collide only once case is folded are both legal here, and `validate` and the
/// sync pass are what refuse them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BuildPath(String);

impl BuildPath {
    pub fn new(value: impl Into<String>) -> BuildResult<Self> {
        let value = value.into();
        if !valid_path(&value) {
            return Err(invalid(format!(
                "build path {value:?} is not relative to a client directory"
            )));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BuildPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// One file the client directory must hold, and where a host says to fetch it.
/// `url` is transport information core forwards and never signs: the same bytes
/// at another URL are the same build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildFile {
    pub path: BuildPath,
    pub sha256: String,
    pub size: u64,
    pub url: String,
}

/// A folder a build sync is authoritative over. A strict folder loses every
/// entry the manifest does not declare.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupRule {
    pub folder: BuildPath,
    pub strict: bool,
}

/// The totals a host stated for its file list, kept separate from the list so a
/// disagreement between them is a refusal instead of a silent sum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildTotals {
    pub files: u64,
    pub bytes: u64,
}

/// A manifest signature. Ed25519 hex is the only encoding v1 knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestSignature {
    pub hex: String,
}

/// The loader a build was produced for. An empty `version` is no loader version,
/// which is what a vanilla build declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoaderRequirement {
    pub kind: LoaderKind,
    pub version: String,
}

/// The Java majors a build accepts. `policy` is the same constraint
/// `instance::install` and `java` already select runtimes with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JavaRequirement {
    pub majors: Vec<u32>,
    pub allow_newer: bool,
}

impl JavaRequirement {
    pub fn policy(&self) -> JavaPolicy {
        JavaPolicy {
            majors: self.majors.clone(),
            allow_newer: self.allow_newer,
        }
    }
}

/// `sha256` of the manifest's canonical bytes: the identity a verified client
/// directory is recorded against, and the thing a launch gate compares. A hex
/// digest stays a `String` because that is the form the database stores it in,
/// which is also why it is `Clone` and not `Copy`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BuildRevision(pub String);

impl BuildRevision {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BuildRevision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// What one client build consists of, as its provider stated it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildManifest {
    pub build: BuildKey,
    pub game_version: String,
    pub loader: LoaderRequirement,
    pub java: JavaRequirement,
    pub files: Vec<BuildFile>,
    pub cleanup: Vec<CleanupRule>,
    pub totals: BuildTotals,
    pub generated_at: DateTime<Utc>,
    pub signature: Option<ManifestSignature>,
}

impl BuildManifest {
    /// Structural validation core performs on every manifest it is handed,
    /// including the ones a host deserialized straight into these forms.
    pub fn validate(&self) -> BuildResult<()> {
        self.validate_key()?;
        self.validate_loader()?;
        self.validate_files()?;
        self.validate_cleanup()?;
        self.validate_totals()?;
        Ok(())
    }

    /// The identity of this manifest's content. Independent of the order fields
    /// or files arrived in, and of where the files were fetched from.
    pub fn revision(&self) -> BuildRevision {
        BuildRevision(format!("{:x}", Sha256::digest(canonical_bytes(self))))
    }

    fn validate_key(&self) -> BuildResult<()> {
        if valid_key(self.build.as_str()) {
            return Ok(());
        }
        Err(invalid(format!(
            "build key {:?} is not 1-64 characters of [A-Za-z0-9._-]",
            self.build.as_str()
        )))
    }

    fn validate_loader(&self) -> BuildResult<()> {
        let version = (!self.loader.version.is_empty()).then(|| self.loader.version.clone());
        let spec = LoaderSpec {
            kind: self.loader.kind,
            version,
        };
        spec.validate(&self.game_version)
            .map_err(|error| invalid(error.to_string()))
    }

    fn validate_files(&self) -> BuildResult<()> {
        if self.files.is_empty() {
            return Err(invalid("a build manifest declares no files"));
        }

        let mut paths = Vec::with_capacity(self.files.len());
        for file in &self.files {
            check_path(file.path.as_str())?;
            if !digest_valid(&file.sha256) {
                return Err(invalid(format!(
                    "{} declares a digest that is not 64 lowercase hex digits",
                    file.path
                )));
            }
            paths.push(&file.path);
        }
        unique_paths(&paths, "file")
    }

    fn validate_cleanup(&self) -> BuildResult<()> {
        let folders: Vec<&BuildPath> = self.cleanup.iter().map(|rule| &rule.folder).collect();
        for folder in &folders {
            check_path(folder.as_str())?;
        }
        unique_paths(&folders, "cleanup folder")
    }

    fn validate_totals(&self) -> BuildResult<()> {
        if self.totals.files != self.files.len() as u64 {
            return Err(invalid(format!(
                "the manifest totals {} files and declares {}",
                self.totals.files,
                self.files.len()
            )));
        }

        let mut bytes = 0u64;
        for file in &self.files {
            bytes = bytes
                .checked_add(file.size)
                .ok_or_else(|| invalid("the declared file sizes do not fit in a byte count"))?;
        }
        if self.totals.bytes != bytes {
            return Err(invalid(format!(
                "the manifest totals {} bytes and the file list sums to {bytes}",
                self.totals.bytes
            )));
        }
        Ok(())
    }
}

/// Where a client directory stands against a build revision. `Syncing` is a fact
/// about a pass that started, never about one that finished: a row left
/// `syncing` by a crash is as unlaunchable as `missing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    Missing,
    Stale,
    Syncing,
    Verified,
}

impl SyncState {
    /// The name this state has in the `sync_state` column, which is also its
    /// serialized name.
    pub fn as_str(self) -> &'static str {
        match self {
            SyncState::Missing => "missing",
            SyncState::Stale => "stale",
            SyncState::Syncing => "syncing",
            SyncState::Verified => "verified",
        }
    }
}

/// One file a sync pass proved byte-for-byte, as the pass recorded it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedFile {
    pub path: BuildPath,
    pub sha256: String,
    pub size: u64,
}

/// An instance that has a build attached to it, and how far the reconciliation
/// of that build had got. The counts are the last completed pass's evidence: a
/// launch re-derives them from bytes, because a row records that a pass ran and
/// cannot say what the directory holds now.
#[derive(Debug, Clone, PartialEq)]
pub struct BuildInstallation {
    pub instance: InstanceId,
    pub build: BuildKey,
    pub revision: BuildRevision,
    pub state: SyncState,
    pub verified_files: u64,
    pub verified_bytes: u64,
    pub synced_at: Option<DateTime<Utc>>,
}

fn invalid(reason: impl Into<String>) -> BuildError {
    BuildError::Invalid {
        reason: reason.into(),
    }
}

fn digest_valid(value: &str) -> bool {
    hash_valid(value, 64) && value == value.to_ascii_lowercase()
}

fn valid_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_path(value: &str) -> bool {
    if value.is_empty() || value.starts_with('/') || value.contains('\\') || value.contains(':') {
        return false;
    }
    if value.chars().any(char::is_control) {
        return false;
    }
    value
        .split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn check_path(value: &str) -> BuildResult<()> {
    if valid_path(value) {
        return Ok(());
    }
    Err(invalid(format!(
        "{value:?} is not a path relative to a client directory"
    )))
}

/// A filesystem that folds case would see one entry where this manifest declared
/// two, so a collision is refused before any byte is written.
fn unique_paths(paths: &[&BuildPath], what: &str) -> BuildResult<()> {
    let mut exact = BTreeSet::new();
    let mut folded: BTreeMap<String, &str> = BTreeMap::new();

    for path in paths {
        if !exact.insert(path.as_str()) {
            return Err(invalid(format!("{what} {path} is declared twice")));
        }
        let fold = path.as_str().to_ascii_lowercase();
        if let Some(other) = folded.get(&fold) {
            return Err(invalid(format!(
                "{what} {other} and {path} collide once case is folded"
            )));
        }
        folded.insert(fold, path.as_str());
    }
    Ok(())
}
