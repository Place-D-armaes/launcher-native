//! Raw asset index schema shared between installation and retention.
use serde::{
    de::{self, MapAccess, Visitor},
    Deserialize, Deserializer,
};
use std::{collections::BTreeMap, ffi::OsStr, fmt, fs, io, io::Write, path::Path, sync::Arc};

use crate::{
    data::layout::LauncherPaths,
    instance::download::manifest::{asset_index_id, ManifestError},
    utils::{
        download::{download_manifest_bytes, metadata_cache, MAX_MANIFEST_BYTES},
        files::{
            self,
            directory::{Directory, FileObservation},
        },
        object_store::catalog::read_open_regular,
    },
};
use sha1::{Digest, Sha1};

use super::{parse, AssetInfo, AssetSyncError};

pub(crate) const VERIFIED_INDEX: &str = "_sonata_verified_asset_index";

struct Expected<'a> {
    id: &'a str,
    size: u64,
    sha1: &'a str,
}

impl<'a> Expected<'a> {
    fn from_manifest(manifest: &'a serde_json::Value) -> Result<Self, ManifestError> {
        Ok(Self {
            id: asset_index_id(manifest)?,
            size: manifest["assetIndex"]["size"]
                .as_u64()
                .filter(|size| *size <= MAX_MANIFEST_BYTES as u64)
                .ok_or_else(|| {
                    ManifestError::ManifestMalformed("invalid assetIndex.size".into())
                })?,
            sha1: manifest["assetIndex"]["sha1"]
                .as_str()
                .filter(|hash| files::hash_valid(hash, 40))
                .ok_or_else(|| {
                    ManifestError::ManifestMalformed("invalid assetIndex.sha1".into())
                })?,
        })
    }

    fn verify(&self, body: &[u8]) -> Result<(), ManifestError> {
        let actual_size = body.len() as u64;
        if actual_size != self.size {
            return Err(self.error(format!(
                "expected {} bytes, received {actual_size}",
                self.size
            )));
        }
        let actual = format!("{:x}", Sha1::digest(body));
        if !actual.eq_ignore_ascii_case(self.sha1) {
            return Err(self.error(format!("expected SHA-1 {}, received {actual}", self.sha1)));
        }
        Ok(())
    }

    fn error(&self, details: impl Into<String>) -> ManifestError {
        ManifestError::AssetIndexIntegrity {
            id: self.id.into(),
            details: details.into(),
        }
    }
}

pub(crate) struct VerifiedIndex {
    id: String,
    body: Vec<u8>,
    url: String,
    index: Index,
}

impl VerifiedIndex {
    pub(crate) async fn download(manifest: &serde_json::Value) -> Result<Self, ManifestError> {
        let expected = Expected::from_manifest(manifest)?;
        let url = manifest["assetIndex"]["url"]
            .as_str()
            .ok_or_else(|| ManifestError::ManifestMalformed("missing assetIndex.url".into()))?;
        let body = download_manifest_bytes(url)
            .await
            .map_err(ManifestError::DownloadFailed)?;
        expected.verify(&body)?;
        let index = serde_json::from_slice(&body).map_err(ManifestError::InvalidAssetIndexJson)?;
        Ok(Self {
            id: expected.id.into(),
            body,
            url: url.into(),
            index,
        })
    }

    pub(crate) fn into_parts(self) -> Result<(IndexPublication, Vec<AssetInfo>), AssetSyncError> {
        let objects = self
            .index
            .objects
            .into_iter()
            .map(|(name, object)| parse::asset(name, Some(&object.hash), object.size))
            .collect::<Result<_, _>>()?;
        Ok((
            IndexPublication {
                id: self.id,
                body: self.body,
                url: self.url,
            },
            objects,
        ))
    }
}

pub(crate) struct IndexPublication {
    id: String,
    body: Vec<u8>,
    url: String,
}

pub(crate) struct PublishedIndex {
    directory: Arc<Directory>,
    name: String,
    file: fs::File,
    observation: FileObservation,
}

impl PublishedIndex {
    fn open(directory: Arc<Directory>, name: String) -> io::Result<(Self, Vec<u8>)> {
        let file = directory.open_file(OsStr::new(&name))?;
        let observation = FileObservation::read(&file)?;
        let index = Self {
            directory,
            name,
            file,
            observation,
        };
        let body = read_open_regular(&index.file, MAX_MANIFEST_BYTES as u64)?;
        index.verify()?;
        Ok((index, body))
    }

    pub(crate) fn verify(&self) -> io::Result<()> {
        self.observation
            .verify(&self.directory, OsStr::new(&self.name), &self.file)
    }
}

impl IndexPublication {
    pub(crate) async fn publish(
        self,
        paths: &LauncherPaths,
        assets: Arc<Directory>,
    ) -> Result<PublishedIndex, ManifestError> {
        let meta = paths.meta().clone();
        async_std::task::spawn_blocking(move || {
            let (index, placed) = (|| -> io::Result<_> {
                let directory = assets.create_child(OsStr::new("indexes"))?;
                let cache = Directory::open_beneath(&meta, Path::new("asset-indexes"), true)?
                    .ok_or(io::ErrorKind::NotFound)?;
                let cache_path = metadata_cache::entry_path(cache.path(), &self.url);
                let cache_name = cache_path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
                let name = format!("{}.json", self.id);
                let write = |file: &mut fs::File| -> io::Result<()> {
                    file.write_all(&self.body)?;
                    file.sync_all()
                };
                directory.with_staged_file(write, |staged, ()| {
                    cache
                        .with_staged_file(write, |staged, ()| staged.replace(&cache, cache_name))?;
                    match staged.publish(&directory, OsStr::new(&name)) {
                        Ok(()) => Ok(()),
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                        Err(error) => Err(error),
                    }
                })?;
                PublishedIndex::open(directory, name)
            })()
            .map_err(files::FileError::from)?;
            if placed != self.body {
                return Err(ManifestError::AssetIndexIntegrity {
                    id: self.id,
                    details: "game index ID already has different bytes".into(),
                });
            }
            Ok(index)
        })
        .await
    }
}

fn open_index_directory(assets: &Path, create: bool) -> io::Result<std::sync::Arc<Directory>> {
    Directory::open_beneath(assets, Path::new("indexes"), create)?
        .ok_or_else(|| io::ErrorKind::NotFound.into())
}

pub(crate) async fn verify_published(
    manifest: &serde_json::Value,
    assets: &Path,
) -> Result<(), ManifestError> {
    let expected = Expected::from_manifest(manifest)?;
    let assets = assets.to_owned();
    let name = format!("{}.json", expected.id);
    let body = async_std::task::spawn_blocking(move || {
        let directory = open_index_directory(&assets, false)?;
        let (_index, bytes) = PublishedIndex::open(directory, name)?;
        Ok::<_, io::Error>(bytes)
    })
    .await
    .map_err(files::FileError::from)?;
    expected.verify(&body)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Index {
    #[serde(deserialize_with = "unique_objects")]
    pub(super) objects: BTreeMap<String, Object>,
    #[serde(rename = "virtual", default, deserialize_with = "present_bool")]
    _virtual: Option<bool>,
    #[serde(
        rename = "map_to_resources",
        default,
        deserialize_with = "present_bool"
    )]
    _resources: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Object {
    pub(super) hash: String,
    #[serde(rename = "size", default, deserialize_with = "present_size")]
    pub(super) size: Option<u64>,
}

// Omission is historical/optional; an explicitly present null is not a bool/size.
fn present_bool<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(deserializer).map(Some)
}

fn present_size<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    u64::deserialize(deserializer).map(Some)
}

fn unique_objects<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Object>, D::Error> {
    struct Objects;
    impl<'de> Visitor<'de> for Objects {
        type Value = BTreeMap<String, Object>;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("an asset object map without duplicate names")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut objects = BTreeMap::new();
            while let Some(name) = map.next_key::<String>()? {
                if objects.insert(name, map.next_value()?).is_some() {
                    return Err(de::Error::custom("duplicate asset object name"));
                }
            }
            Ok(objects)
        }
    }
    deserializer.deserialize_map(Objects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::config::Config;

    #[async_std::test]
    async fn verified_index_publication_and_reinstall_use_the_same_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let paths = LauncherPaths::resolve(&Config {
            root_override: Some(temp.path().join("launcher with spaces")),
            ..Config::init()
        })
        .await
        .unwrap();
        let assets = Directory::open_beneath(paths.assets(), Path::new(""), true)
            .unwrap()
            .unwrap();
        let body = br#"{"objects":{}}"#;
        let url = "https://example.invalid/index.json";
        for _ in 0..2 {
            let published = IndexPublication {
                id: "platform-index".into(),
                body: body.to_vec(),
                url: url.into(),
            }
            .publish(&paths, assets.clone())
            .await
            .unwrap();
            published.verify().unwrap();
            assert_eq!(
                fs::read(paths.assets().join("indexes/platform-index.json")).unwrap(),
                body
            );
            assert_eq!(
                fs::read(metadata_cache::entry_path(
                    &paths.meta().join("asset-indexes"),
                    url
                ))
                .unwrap(),
                body
            );
        }
    }
}
