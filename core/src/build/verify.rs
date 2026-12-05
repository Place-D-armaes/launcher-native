//! Verification of a build manifest, by explicit host choice only.
//!
//! Core never decides how much it trusts a manifest: `Config` carries a
//! `ManifestVerification`, `None` refuses every build entry point, and
//! `Unverified` is only ever reached because a host named it. A `VerifiedManifest`
//! is a type-state — nothing but a `ManifestVerifier` produces one, so a build
//! flow cannot carry an unchecked manifest where a checked one is expected.
//!
//! Ed25519 signs `canonical_bytes`: a fixed field order, files and cleanup rules
//! ordered by path bytes, Java majors sorted, URLs excluded because a location is
//! not content, `generated_at` as RFC 3339 UTC, and every value length-prefixed
//! so no value can imitate a field boundary. The bytes a provider signs and the
//! bytes core verifies are the same regardless of the order its JSON listed
//! fields in.
use async_trait::async_trait;
use ed25519_dalek::{Signature, VerifyingKey};

use crate::build::model::{BuildFile, BuildKey, BuildManifest, CleanupRule, ManifestSignature};

const PUBLIC_KEY_BYTES: usize = 32;
const SIGNATURE_BYTES: usize = 64;

/// How this launcher checks a manifest. Carried by `Config`; the core has no
/// default of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestVerification {
    /// Signatures are not checked. A host-visible decision, never a fallback.
    Unverified,
    Ed25519 {
        public_key_hex: String,
    },
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum VerifyError {
    /// The host never named a verification mode. No manifest is acceptable.
    #[error("no manifest verification is configured")]
    NotConfigured,

    #[error("manifest signature is invalid for build {build}")]
    Invalid { build: BuildKey },

    #[error("manifest carries no signature")]
    SignatureMissing { build: BuildKey },

    #[error("configured public key is invalid: {0}")]
    Key(String),
}

#[async_trait]
pub trait ManifestVerifier: Send + Sync {
    async fn verify(&self, manifest: &BuildManifest) -> Result<VerifiedManifest, VerifyError>;
}

/// A manifest one verifier accepted.
#[derive(Debug, Clone)]
pub struct VerifiedManifest(BuildManifest);

impl VerifiedManifest {
    pub fn manifest(&self) -> &BuildManifest {
        &self.0
    }
}

#[derive(Debug, Clone, Default)]
pub struct Unverified;

#[async_trait]
impl ManifestVerifier for Unverified {
    async fn verify(&self, manifest: &BuildManifest) -> Result<VerifiedManifest, VerifyError> {
        Ok(VerifiedManifest(manifest.clone()))
    }
}

/// The verifier bootstrap installs when `Config::manifest_verification` is
/// `None`: every entry point answers `VerifierNotConfigured`, and no manifest
/// reaches cleanup or a client directory.
#[derive(Debug, Clone, Default)]
pub struct VerifierRefused;

#[async_trait]
impl ManifestVerifier for VerifierRefused {
    async fn verify(&self, _manifest: &BuildManifest) -> Result<VerifiedManifest, VerifyError> {
        Err(VerifyError::NotConfigured)
    }
}

#[derive(Debug, Clone)]
pub struct Ed25519Verifier {
    public_key: [u8; PUBLIC_KEY_BYTES],
}

impl Ed25519Verifier {
    /// Takes the key hex in either case: a key is copied out of a config file or
    /// a provider page, and the case it was copied in is not a property of it.
    pub fn from_hex(public_key_hex: &str) -> Result<Self, VerifyError> {
        let decoded =
            hex::decode(public_key_hex).map_err(|error| VerifyError::Key(error.to_string()))?;
        let declared = decoded.len();
        let public_key: [u8; PUBLIC_KEY_BYTES] = decoded.try_into().map_err(|_| {
            VerifyError::Key(format!(
                "expected {PUBLIC_KEY_BYTES} bytes, found {declared}"
            ))
        })?;

        VerifyingKey::from_bytes(&public_key)
            .map_err(|error| VerifyError::Key(error.to_string()))?;
        Ok(Self { public_key })
    }
}

#[async_trait]
impl ManifestVerifier for Ed25519Verifier {
    async fn verify(&self, manifest: &BuildManifest) -> Result<VerifiedManifest, VerifyError> {
        let Some(signature) = manifest.signature.as_ref() else {
            return Err(VerifyError::SignatureMissing {
                build: manifest.build.clone(),
            });
        };

        let public_key = VerifyingKey::from_bytes(&self.public_key)
            .map_err(|error| VerifyError::Key(error.to_string()))?;
        let signature = signature_bytes(signature, &manifest.build)?;

        public_key
            .verify_strict(&canonical_bytes(manifest), &signature)
            .map_err(|_| VerifyError::Invalid {
                build: manifest.build.clone(),
            })?;
        Ok(VerifiedManifest(manifest.clone()))
    }
}

fn signature_bytes(
    signature: &ManifestSignature,
    build: &BuildKey,
) -> Result<Signature, VerifyError> {
    let rejected = || VerifyError::Invalid {
        build: build.clone(),
    };
    let decoded = hex::decode(signature.hex.as_str()).map_err(|_| rejected())?;
    let raw: [u8; SIGNATURE_BYTES] = decoded.try_into().map_err(|_| rejected())?;
    Ok(Signature::from_bytes(&raw))
}

pub(crate) fn canonical_bytes(manifest: &BuildManifest) -> Vec<u8> {
    let mut files: Vec<&BuildFile> = manifest.files.iter().collect();
    files.sort_by(|left, right| path_bytes(&left.path).cmp(path_bytes(&right.path)));
    let mut rules: Vec<&CleanupRule> = manifest.cleanup.iter().collect();
    rules.sort_by(|left, right| path_bytes(&left.folder).cmp(path_bytes(&right.folder)));
    let mut majors = manifest.java.majors.clone();
    majors.sort_unstable();

    let mut bytes = Vec::new();
    field(&mut bytes, "form", "sonata.build.v1");
    field(&mut bytes, "build", manifest.build.as_str());
    field(&mut bytes, "game_version", &manifest.game_version);
    field(&mut bytes, "loader", manifest.loader.kind.as_str());
    field(&mut bytes, "loader_version", &manifest.loader.version);
    field(
        &mut bytes,
        "java_majors",
        &majors
            .iter()
            .map(|major| major.to_string())
            .collect::<Vec<_>>()
            .join(","),
    );
    field(
        &mut bytes,
        "java_allow_newer",
        marker(manifest.java.allow_newer),
    );

    field(&mut bytes, "files", &manifest.files.len().to_string());
    for file in &files {
        field(&mut bytes, "file_path", file.path.as_str());
        field(&mut bytes, "file_sha256", &file.sha256);
        field(&mut bytes, "file_size", &file.size.to_string());
    }

    field(&mut bytes, "cleanup", &manifest.cleanup.len().to_string());
    for rule in &rules {
        field(&mut bytes, "cleanup_folder", rule.folder.as_str());
        field(&mut bytes, "cleanup_strict", marker(rule.strict));
    }

    field(
        &mut bytes,
        "total_files",
        &manifest.totals.files.to_string(),
    );
    field(
        &mut bytes,
        "total_bytes",
        &manifest.totals.bytes.to_string(),
    );
    field(
        &mut bytes,
        "generated_at",
        &manifest.generated_at.to_rfc3339(),
    );
    bytes
}

fn path_bytes(path: &crate::build::model::BuildPath) -> &[u8] {
    path.as_str().as_bytes()
}

fn marker(value: bool) -> &'static str {
    if value {
        "1"
    } else {
        "0"
    }
}

fn field(bytes: &mut Vec<u8>, name: &str, value: &str) {
    bytes.extend_from_slice(name.as_bytes());
    bytes.extend_from_slice(b"=");
    bytes.extend_from_slice(value.len().to_string().as_bytes());
    bytes.extend_from_slice(b":");
    bytes.extend_from_slice(value.as_bytes());
    bytes.push(b'\n');
}
