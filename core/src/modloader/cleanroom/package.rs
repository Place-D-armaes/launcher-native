use std::{
    collections::HashMap,
    io::{self, Seek},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::Deserialize;
use serde_json::Value;

use crate::{
    modloader::{
        archive, cleanroom::releases::CleanroomRelease, components, error::ModloaderError,
        error::Result, model::MetadataPin, repository::Repository,
    },
    utils::download::transfer::{self, Cancel},
    utils::{
        files::{
            self,
            directory::{Directory, FileObservation},
        },
        object_store::catalog::read_open_regular,
    },
};

const MAX_PACK_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ALL_PATCH_BYTES: u64 = 64 * 1024 * 1024;

async fn read_pack_json(
    root: &Arc<Directory>,
    path: PathBuf,
    remaining: u64,
) -> io::Result<Vec<u8>> {
    let root = root.clone();
    async_std::task::spawn_blocking(move || {
        let parent = root.open_entry_parent(&path)?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let file = parent.open_file(name)?;
        let witness = FileObservation::read(&file)?;
        let bytes = read_open_regular(&file, remaining.min(MAX_PACK_BYTES))?;
        witness.verify(&parent, name, &file)?;
        Ok(bytes)
    })
    .await
}

#[derive(Deserialize)]
struct Pack {
    #[serde(rename = "formatVersion")]
    format_version: u32,
    components: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    uid: String,
    version: String,
}

pub async fn prepare(
    repo: &Repository,
    release: &CleanroomRelease,
    work: &std::sync::Arc<crate::utils::files::directory::Directory>,
    maven: &std::sync::Arc<crate::utils::files::directory::Directory>,
    cancel: &Cancel,
) -> Result<components::Components> {
    const ARCHIVE: &str = "cleanroom.zip";

    transfer::download_in(
        &release.archive_url,
        crate::utils::download::destination::Destination::Within(work.clone(), ARCHIVE.into()),
        None,
        cancel,
    )
    .await?;

    let expected = release.archive_sha256.clone();
    let target = work.clone();
    let unpack = async_std::task::spawn_blocking(move || {
        let name = std::ffi::OsStr::new(ARCHIVE);
        let mut input = target.open_file(name)?;
        let witness = FileObservation::read(&input)?;
        if !files::sha256_open_file(&input)?.eq_ignore_ascii_case(&expected) {
            return Err(ModloaderError::Invalid(
                "Cleanroom archive checksum mismatch".into(),
            ));
        }
        witness.verify(&target, name, &input)?;
        input.rewind()?;
        let unpack = target.create_child(std::ffi::OsStr::new("mmc"))?;
        let mut zip = zip::ZipArchive::new(input)?;
        archive::extract_from(&mut zip, &unpack, &[])?;
        witness.verify(&target, name, &zip.into_inner())?;
        Ok::<_, ModloaderError>(unpack)
    })
    .await?;

    let root = if release.archive_root.is_empty() {
        unpack
    } else {
        unpack.open_relative(Path::new(&release.archive_root))?
    };

    let pack: Pack = serde_json::from_slice(
        &read_pack_json(&root, "mmc-pack.json".into(), MAX_PACK_BYTES).await?,
    )?;
    if pack.format_version != 1 || pack.components.len() > 128 {
        return Err(ModloaderError::Unsupported("MMC pack format".into()));
    }

    let mut local = HashMap::new();
    let mut roots = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut patch_bytes_remaining = MAX_ALL_PATCH_BYTES;

    for entry in pack.components {
        cancel.check()?;
        if !seen.insert(entry.uid.clone()) || entry.uid.contains(['/', '\\', ':']) {
            return Err(ModloaderError::Invalid("invalid/duplicate MMC uid".into()));
        }

        let patch = Path::new("patches").join(format!("{}.json", entry.uid));

        match read_pack_json(&root, patch, patch_bytes_remaining).await {
            Ok(bytes) => {
                patch_bytes_remaining -= bytes.len() as u64;
                local.insert(entry.uid.clone(), serde_json::from_slice::<Value>(&bytes)?);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }

        roots.push((entry.uid, entry.version));
    }

    if !roots
        .iter()
        .any(|(uid, v)| uid == "net.minecraft" && v == "1.12.2")
    {
        return Err(ModloaderError::Invalid(
            "Cleanroom pack must target 1.12.2".into(),
        ));
    }

    archive::stage_embedded_libraries(&root, "libraries", maven.clone(), cancel).await?;

    let mut result = components::prism(
        repo,
        "1.12.2",
        "https://meta.prismlauncher.org/v1/",
        local,
        roots,
    )
    .await?;

    let declared = components::policy(&result.manifest)?;
    let compatible = declared.intersect(&release.java).map_err(|_| {
        ModloaderError::Invalid("descriptor conflicts with Cleanroom Java metadata".into())
    })?;

    result.manifest["compatibleJavaMajors"] = serde_json::json!(compatible.majors);
    result.pins.push(MetadataPin {
        url: release.archive_url.clone(),
        sha256: release.archive_sha256.clone(),
    });

    Ok(result)
}
