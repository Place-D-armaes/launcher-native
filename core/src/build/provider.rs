//! The one thing core asks of a host's build provider.
//!
//! Core performs no manifest request. A host adapter fetches, maps its own DTOs
//! onto a `BuildManifest` — signature included — and answers for the build key
//! core named. `install_source` says where the game and loader plumbing (the
//! version manifest, libraries, assets, processors) comes from, which is what
//! `NewInstance::{manifest_url, meta_provider}` already consumes.
use async_trait::async_trait;

use crate::{
    account::provider::ProviderError,
    build::model::{BuildKey, BuildManifest},
    version::provider::MetaProvider,
};

#[async_trait]
pub trait ManifestProvider: Send + Sync {
    /// The manifest for one build, in core's forms. A provider that has no such
    /// build answers `ProviderError::Transport` with what its service said, and a
    /// refused request answers the same way: core never guesses a manifest.
    async fn manifest(&self, build: &BuildKey) -> Result<BuildManifest, ProviderError>;

    /// Where the version metadata this build is installed on comes from.
    async fn install_source(
        &self,
        manifest: &BuildManifest,
    ) -> Result<InstallSource, ProviderError>;
}

#[derive(Debug, Clone)]
pub struct InstallSource {
    pub meta_provider: MetaProvider,
    pub manifest_url: String,
}

/// A host or test that already holds the manifest it is asked for.
#[derive(Debug, Clone)]
pub struct StaticManifestProvider(pub BuildManifest);

#[async_trait]
impl ManifestProvider for StaticManifestProvider {
    async fn manifest(&self, build: &BuildKey) -> Result<BuildManifest, ProviderError> {
        if self.0.build != *build {
            return Err(ProviderError::Transport(format!(
                "no manifest held for build {build}"
            )));
        }
        Ok(self.0.clone())
    }

    /// A manifest held in hand says nothing about where its game metadata comes
    /// from, so a host that wants installs through this provider supplies its own
    /// adapter instead of borrowing this answer.
    async fn install_source(
        &self,
        manifest: &BuildManifest,
    ) -> Result<InstallSource, ProviderError> {
        Err(ProviderError::Transport(format!(
            "the static manifest for {} carries no install source",
            manifest.build
        )))
    }
}
