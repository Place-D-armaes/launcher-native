use std::{path::PathBuf, sync::Arc};

use crate::version::provider::MetaProvider;

pub struct Config {
    pub root_override: Option<PathBuf>,
    pub dirs: DirOverrides,
    pub database_url: Option<String>,
    /// Supplied by the host application; the core never reads credentials from
    /// process environment during bootstrap.
    pub curseforge_api_key: Option<String>,
    /// Where a refresh credential is kept. `None` is the OS credential store:
    /// the core has no other vault to fall back to.
    pub credential_vault: Option<Arc<dyn crate::account::vault::CredentialVault>>,
    /// The host's identity service, which trades a stored refresh credential
    /// for a new access token. `None` means the host renews on its own side:
    /// core then never mints a token and hands out only what it was given.
    pub identity_provider: Option<Arc<dyn crate::account::provider::IdentityProvider>>,
    /// How a build manifest is checked. `None` refuses every build entry point
    /// with `BuildError::VerifierNotConfigured`: `Unverified` is a host's visible
    /// decision, never a default the core reaches on its own.
    pub manifest_verification: Option<crate::build::verify::ManifestVerification>,
    /// Host policy for automatic first-run discovery. Explicit rediscovery stays
    /// available; disabling startup discovery does not alter persisted flags.
    pub discover_java_on_startup: bool,

    pub meta_provider: MetaProvider,
}

#[derive(Default)]
pub struct DirOverrides {
    pub libraries: Option<PathBuf>,
    pub assets: Option<PathBuf>,
    pub instances: Option<PathBuf>,
    pub java_runtimes: Option<PathBuf>,
    pub meta: Option<PathBuf>,
    pub cache_db: Option<PathBuf>,
}

pub const DEFAULT_EVENTBUS_CAPACITY: usize = 1024;

impl Config {
    pub fn init() -> Self {
        Self {
            root_override: None,
            dirs: DirOverrides::default(),
            database_url: None,
            curseforge_api_key: None,
            credential_vault: None,
            identity_provider: None,
            manifest_verification: None,
            discover_java_on_startup: true,

            meta_provider: MetaProvider::Prism,
        }
    }
}
