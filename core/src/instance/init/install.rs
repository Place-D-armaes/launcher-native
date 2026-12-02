use std::{path::PathBuf, sync::Arc, time::Instant};

use crate::{
    data::{
        db::Database,
        layout::LauncherPaths,
        registry::operation::{
            handle::OperationHandle,
            message::{
                stage::{OperationStage, StageResult},
                status::Outcome,
            },
        },
    },
    instance::{
        self,
        download::{
            artifacts::{self, Wanted},
            assets::{
                index::{IndexPublication, VerifiedIndex, VERIFIED_INDEX},
                AssetsData,
            },
            transfer::Cancel,
        },
        init::{
            self,
            error::{InitError, Result},
            model::InstalledProfile,
            workspace::InstallWorkspace,
        },
        model::InstanceId,
    },
    java::{model::JavaRuntime, policy::JavaPolicy},
    modloader::{
        self,
        catalog::ModloaderCatalog,
        cleanroom, components,
        error::ModloaderError,
        fabric_quilt, forge,
        model::{LoaderKind, LoaderSpec, MetadataPin},
    },
    version::provider::MetaProvider,
};

fn complete(op: &OperationHandle, stage: OperationStage, started: Instant) {
    op.complete_stage(StageResult {
        stage,
        status: Outcome::Completed,
        duration_secs: started.elapsed().as_secs_f64(),
        error: None,
    });
}

pub(crate) struct InstallRequest {
    pub(crate) instance_id: InstanceId,
    pub(crate) game_version: String,
    pub(crate) manifest_url: String,
    pub(crate) meta_provider: MetaProvider,
    pub(crate) loader: LoaderSpec,
}

pub(crate) struct InstallContext<'a> {
    pub(crate) paths: &'a LauncherPaths,
    pub(crate) db: Arc<Database>,
    pub(crate) catalog: &'a ModloaderCatalog,
    // Java runtimes that can be used during modloader installation.
    pub(crate) modloader_java_runtimes: &'a [Arc<JavaRuntime>],
    pub(crate) java_use: &'a crate::java::managed::process::JavaUse,
    pub(crate) op: &'a OperationHandle,
    pub(crate) cancel: &'a Cancel,
}

pub(crate) fn resolve_install_sequence(loader: &LoaderSpec) -> Vec<OperationStage> {
    let mut stages = vec![OperationStage::FetchManifest, OperationStage::DownloadLibs];

    match loader.kind {
        LoaderKind::Forge | LoaderKind::NeoForge => stages.extend(forge::install_sequence()),
        _ => {}
    }

    stages.extend([OperationStage::DownloadAssets, OperationStage::VerifyFiles]);

    stages
}

#[cfg(test)]
pub(super) fn profile_checkpoint(paths: &LauncherPaths) -> uuid::Uuid {
    uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_OID,
        &crate::utils::files::path_key(paths.root()),
    )
}

pub(crate) async fn execute<'a>(
    request: &InstallRequest,
    context: &InstallContext<'a>,
) -> Result<InstalledProfile> {
    context.cancel.check()?;
    request.loader.validate(&request.game_version)?;

    init::retention::attach(
        context.db.clone(),
        context.paths.libraries().clone(),
        context.cancel.clone(),
    )
    .await?;

    let workspace = InstallWorkspace::create_owned(
        context.paths,
        request.instance_id,
        context.cancel,
        &context.db,
    )
    .await?;

    let result = async {
        let unvalidated_profile = install(request, context, &workspace).await?;

        context.cancel.check()?;

        let started = Instant::now();
        context
            .op
            .start_stage_determinable(OperationStage::VerifyFiles);

        let (artifacts, verification) = artifacts::finish_in(
            unvalidated_profile.wanted,
            workspace.open_maven_dir()?,
            context.op,
            context.cancel,
        )
        .await?;

        let profile = InstalledProfile {
            format_version: unvalidated_profile.format_version,
            minecraft: unvalidated_profile.minecraft,
            loader: unvalidated_profile.loader,
            manifest: unvalidated_profile.manifest,
            java: unvalidated_profile.java,
            libraries_root: unvalidated_profile.libraries_root,
            artifacts,
            metadata: unvalidated_profile.metadata,
        };

        context.cancel.check()?;

        let assets_directory = unvalidated_profile.assets_directory;
        let index = unvalidated_profile
            .asset_index
            .publish(context.paths, assets_directory.clone())
            .await?;
        #[cfg(test)]
        crate::instance::content::install::checkpoints::wait(
            profile_checkpoint(context.paths),
            "verified-profile",
        )
        .await;
        init::storage::publish_verified(&context.db, request.instance_id, &profile, || {
            verification.verify(context.cancel)?;
            unvalidated_profile
                .processor_outputs
                .verify(context.cancel)?;
            assets_directory.verify_location()?;
            index.verify()?;
            Ok(())
        })
        .await?;

        complete(context.op, OperationStage::VerifyFiles, started);

        Ok::<InstalledProfile, InitError>(profile)
    }
    .await;

    match result {
        Ok(profile) => {
            if let Err(cleanup_error) = workspace.cleanup_work().await {
                tracing::warn!(
                    error = %cleanup_error,
                    "Failed to remove installation work files"
                );
            }

            Ok(profile)
        }
        Err(install_error) => {
            if let Err(cleanup_error) = workspace.cleanup_failed().await {
                tracing::warn!(
                    error = %cleanup_error,
                    "Failed to remove unfinished installation"
                );
            }

            Err(install_error)
        }
    }
}

pub(crate) struct UnvalidatedProfile {
    format_version: u32,
    minecraft: String,
    loader: LoaderSpec,
    manifest: serde_json::Value,
    java: JavaPolicy,
    libraries_root: PathBuf,
    wanted: Vec<Wanted>,
    processor_outputs: forge::VerifiedOutputs,
    metadata: Vec<MetadataPin>,
    asset_index: IndexPublication,
    assets_directory: Arc<crate::utils::files::directory::Directory>,
}

async fn install<'a>(
    request: &InstallRequest,
    context: &InstallContext<'a>,
    workspace: &InstallWorkspace,
) -> Result<UnvalidatedProfile> {
    context.cancel.check()?;

    let loader_spec = request.loader.clone();

    let previous_installation = init::storage::load(&context.db, request.instance_id).await?;

    let pinned_repo = context.catalog.repository.pinned(
        previous_installation
            .as_ref()
            .filter(|p| p.loader == loader_spec && p.minecraft == request.game_version)
            .map(|p| p.metadata.as_slice())
            .unwrap_or(&[]),
    );

    let repo = &pinned_repo;

    let started = Instant::now();
    context
        .op
        .start_stage_indeterminable(OperationStage::FetchManifest);

    // Installer downloads, extraction and processor work stay below the held
    // generation directories.
    let work_directory = workspace.open_work_dir()?;
    let maven_directory = workspace.open_maven_dir()?;

    let mut game_components = if loader_spec.kind == LoaderKind::Cleanroom {
        cleanroom::prepare(
            cleanroom::PrepareRequest {
                loader_version: loader_spec
                    .version
                    .clone()
                    .ok_or_else(|| ModloaderError::Invalid("missing loader version".into()))?,
            },
            cleanroom::PrepareContext {
                repo,
                maven: &maven_directory,
                work: &work_directory,
                cancel: context.cancel,
            },
        )
        .await?
    } else {
        instance::prepare::prepare(
            instance::prepare::PrepareRequest {
                game_version: &request.game_version,
                manifest_url: &request.manifest_url,
                meta_provider: request.meta_provider,
            },
            instance::prepare::PrepareContext {
                repo: repo,
                cancel: context.cancel,
            },
        )
        .await?
    };

    // Forge installation requires post install steps.
    let mut forge_installer = None;

    if matches!(loader_spec.kind, LoaderKind::Fabric | LoaderKind::Quilt) {
        game_components = fabric_quilt::prepare(
            fabric_quilt::PrepareRequest {
                game_version: &request.game_version,
                loader_kind: loader_spec.kind,
                loader_version: loader_spec
                    .version
                    .clone()
                    .ok_or_else(|| ModloaderError::Invalid("missing loader version".into()))?,
            },
            &fabric_quilt::PrepareContext {
                repo,
                cancel: context.cancel,
            },
            game_components,
        )
        .await?;
    } else if matches!(loader_spec.kind, LoaderKind::Forge | LoaderKind::NeoForge) {
        let prepared = forge::prepare(
            forge::PrepareRequest {
                game_version: request.game_version.clone(),
                loader_kind: loader_spec.kind,
                loader_version: loader_spec
                    .version
                    .clone()
                    .ok_or_else(|| ModloaderError::Invalid("missing loader version".into()))?,
            },
            &forge::PrepareContext {
                repo,
                catalog: context.catalog,
                maven: &maven_directory,
                work: &work_directory,
                op: context.op,
                cancel: context.cancel,
            },
            game_components,
        )
        .await?;

        game_components = prepared.components;
        forge_installer = prepared.pending_processors;
    }

    let java_runtime_policy = components::policy(&game_components.manifest)?;

    complete(context.op, OperationStage::FetchManifest, started);

    let mut wanted = artifacts::parse(&mut game_components.manifest, &game_components.maven_files)?;

    let started = Instant::now();
    context
        .op
        .start_stage_determinable(OperationStage::DownloadLibs);

    let hydrated_hashes = Box::pin(artifacts::hydrate_in(
        &wanted,
        &workspace.open_maven_dir()?,
        workspace.open_blob_store()?,
        context.cancel,
        context.op,
    ))
    .await?;
    // Pin resolved sidecar/downloaded SHA-1 digests onto downloaded artifacts
    // before any Forge/NeoForge processor receives write access to `maven/`.
    for item in &mut wanted {
        if item.sha1.is_none() {
            if let Some(sha1) = hydrated_hashes.get(&item.path) {
                item.sha1 = Some(sha1.clone());
            }
        }
    }

    complete(context.op, OperationStage::DownloadLibs, started);

    let processor_outputs = if let Some(prepared) = forge_installer {
        modloader::forge::finalize_retained(
            forge::FinalizeRequest {
                game_version: &request.game_version,
                prepared,
                generation: workspace.open_generation_dir()?,
                maven: workspace.open_maven_dir()?,
                game_java: &java_runtime_policy,
                failure_logs_dir: Some(context.paths.root().join("logs").join("installer")),
            },
            &forge::FinalizeContext {
                modloader_java_runtimes: context.modloader_java_runtimes,
                op: context.op,
                cancel: context.cancel,
            },
            &game_components,
            context.java_use,
        )
        .await?
    } else {
        forge::VerifiedOutputs::default()
    };

    context.cancel.check()?;

    let (asset_index, assets) = context
        .cancel
        .run(VerifiedIndex::download(&game_components.manifest))
        .await??
        .into_parts()?;

    let (_, assets_directory) = AssetsData::sync_with_cancellation(
        assets,
        context.paths,
        Arc::clone(&context.db),
        context.op,
        context.cancel,
    )
    .await?;

    #[cfg(all(test, unix))]
    crate::instance::content::install::checkpoints::wait(
        profile_checkpoint(context.paths),
        "assets-synchronized",
    )
    .await;

    game_components.manifest[VERIFIED_INDEX] = serde_json::Value::Bool(true);
    let profile = UnvalidatedProfile {
        format_version: 1,
        minecraft: request.game_version.clone(),
        loader: loader_spec,
        manifest: game_components.manifest,
        java: java_runtime_policy,
        libraries_root: workspace.relative_maven_dir().to_path_buf(),
        wanted,
        processor_outputs,
        metadata: game_components.pins,
        asset_index,
        assets_directory,
    };

    Ok(profile)
}
