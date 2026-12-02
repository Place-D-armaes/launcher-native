use http_types::Url;
use serde::Deserialize;
use serde_json::Value;

use crate::{modloader::model::MetadataPin, utils::download::http::get_bytes, utils::files};

use crate::modloader::{
    error::{ModloaderError, Result},
    model::LoaderKind,
    repository::Repository,
};

#[derive(Deserialize)]
struct RawMetaLoader {
    version: String,
    stable: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(from = "RawMetaLoader")]
pub struct MetaLoader {
    pub version: String,
    pub stable: bool,
}

impl From<RawMetaLoader> for MetaLoader {
    fn from(raw: RawMetaLoader) -> Self {
        let stable = raw
            .stable
            .unwrap_or_else(|| !is_prerelease_version(&raw.version));
        Self {
            version: raw.version,
            stable,
        }
    }
}

fn is_prerelease_version(version: &str) -> bool {
    let without_build = version.split_once('+').map_or(version, |(main, _)| main);
    without_build.contains('-')
}

fn cmp_loader_version(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    let (main_a, build_a) = a.split_once('+').unwrap_or((a, ""));
    let (main_b, build_b) = b.split_once('+').unwrap_or((b, ""));
    let (core_a, pre_a) = match main_a.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (main_a, None),
    };
    let (core_b, pre_b) = match main_b.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (main_b, None),
    };

    let mut seg_a = core_a.split('.');
    let mut seg_b = core_b.split('.');
    loop {
        match (seg_a.next(), seg_b.next()) {
            (Some(sa), Some(sb)) => {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    _ => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(rest), None) => {
                if std::iter::once(rest)
                    .chain(seg_a)
                    .any(|s| s.parse::<u64>().ok() != Some(0))
                {
                    return Ordering::Greater;
                }
                break;
            }
            (None, Some(rest)) => {
                if std::iter::once(rest)
                    .chain(seg_b)
                    .any(|s| s.parse::<u64>().ok() != Some(0))
                {
                    return Ordering::Less;
                }
                break;
            }
            (None, None) => break,
        }
    }

    let pre_ord = match (pre_a, pre_b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(pa), Some(pb)) => {
            let mut ia = pa.split('.');
            let mut ib = pb.split('.');
            loop {
                match (ia.next(), ib.next()) {
                    (Some(sa), Some(sb)) => {
                        let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                            (Ok(na), Ok(nb)) => na.cmp(&nb),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => sa.cmp(sb),
                        };
                        if ord != Ordering::Equal {
                            break ord;
                        }
                    }
                    (Some(_), None) => break Ordering::Greater,
                    (None, Some(_)) => break Ordering::Less,
                    (None, None) => break Ordering::Equal,
                }
            }
        }
    };

    pre_ord
        .then_with(|| build_a.cmp(build_b))
        .then_with(|| a.cmp(b))
}

fn parse_versions(kind: LoaderKind, bytes: &[u8]) -> Result<Vec<MetaLoaderEntry>> {
    let mut entries: Vec<MetaLoaderEntry> = serde_json::from_slice(bytes)?;
    if kind == LoaderKind::Quilt {
        entries.sort_by(|a, b| cmp_loader_version(&b.loader.version, &a.loader.version));
    }
    Ok(entries)
}

#[derive(Debug, Clone, Deserialize)]
pub struct MetaLoaderEntry {
    pub loader: MetaLoader,
}

const FABRIC_ENDPOINT: &'static str = "https://meta.fabricmc.net/v2/versions/loader/";
const QUILT_ENDPOINT: &'static str = "https://meta.quiltmc.org/v3/versions/loader/";

fn endpoint(kind: LoaderKind, segments: &[&str]) -> Result<Url> {
    let base = match kind {
        LoaderKind::Fabric => FABRIC_ENDPOINT,
        LoaderKind::Quilt => QUILT_ENDPOINT,
        _ => return Err(ModloaderError::Invalid("expected Fabric or Quilt".into())),
    };

    let mut url = Url::parse(base).map_err(|e| ModloaderError::Invalid(e.to_string()))?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| ModloaderError::Invalid("invalid Meta base URL".into()))?;
        path.pop_if_empty();

        for segment in segments {
            if segment.is_empty()
                || matches!(*segment, "." | "..")
                || segment.contains('/')
                || segment.contains('\\')
            {
                return Err(ModloaderError::Invalid("invalid Meta path segment".into()));
            }

            path.push(segment);
        }
    }

    Ok(url)
}

pub async fn versions(kind: LoaderKind, mc: &str) -> Result<Vec<MetaLoaderEntry>> {
    let url = endpoint(kind, &[mc])?;
    let bytes = get_bytes(url.as_str(), 4 * 1024 * 1024).await?;

    parse_versions(kind, &bytes)
}

pub struct LoaderProfile {
    pub manifest: Value,
    pub pin: MetadataPin,
}

pub async fn profile(
    repo: &Repository,
    kind: LoaderKind,
    mc: &str,
    loader: &str,
) -> Result<LoaderProfile> {
    let url = endpoint(kind, &[mc, loader, "profile", "json"])?;

    // The exact profile validates compatibility; a live catalog is unnecessary
    // when repairing a pinned installation offline.
    let manifest_bytes = repo.bytes(url.as_str(), None).await?;
    let manifest_value: Value = serde_json::from_slice(&manifest_bytes)?;

    if manifest_value.get("inheritsFrom").and_then(Value::as_str) != Some(mc) {
        return Err(ModloaderError::Invalid(
            "loader profile targets another Minecraft".into(),
        ));
    }

    let main_class = manifest_value
        .get("mainClass")
        .and_then(Value::as_str)
        .ok_or_else(|| ModloaderError::Invalid("loader profile has no mainClass".into()))?;
    if !crate::modloader::archive::validate_main_class(main_class) {
        return Err(ModloaderError::Invalid(
            "loader profile has invalid mainClass".into(),
        ));
    }

    let pin = MetadataPin {
        url: url.to_string(),
        sha256: files::sha256(&manifest_bytes),
    };

    Ok(LoaderProfile {
        manifest: manifest_value,
        pin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::{
        modloader::{
            model::{LoaderKind, MetadataPin},
            repository::Repository,
        },
        utils::files,
    };

    #[async_std::test]
    async fn pinned_fabric_and_quilt_profiles_load_without_catalog_or_network() {
        for (kind, host, version) in [
            (LoaderKind::Fabric, "meta.fabricmc.net", "v2"),
            (LoaderKind::Quilt, "meta.quiltmc.org", "v3"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let url =
                format!("https://{host}/{version}/versions/loader/1.20.1/fixture/profile/json");
            let data =
                serde_json::to_vec(&json!({"inheritsFrom":"1.20.1","mainClass":"example.Loader"}))
                    .unwrap();
            files::atomic_write(
                &temp
                    .path()
                    .join(format!("{}.json", files::sha256(url.as_bytes()))),
                &data,
            )
            .unwrap();
            let repo = Repository::new(temp.path().into()).pinned(&[MetadataPin {
                url,
                sha256: files::sha256(&data),
            }]);
            let profile = profile(&repo, kind, "1.20.1", "fixture").await.unwrap();
            assert_eq!(profile.manifest["mainClass"], "example.Loader");
        }
    }

    #[test]
    fn quilt_versions_infer_stability_and_sort_semver_descending() {
        let payload = serde_json::to_vec(&json!([
            {"loader": {"version": "0.20.0-beta.9", "build": 9}},
            {"loader": {"version": "0.20.0-beta.10", "build": 10}},
            {"loader": {"version": "0.24.0", "build": 0}},
            {"loader": {"version": "0.30.2-beta.1", "build": 1}},
            {"loader": {"version": "0.30.2", "build": 0}},
            {"loader": {"version": "0.31.0-beta.6", "build": 6}},
            {"loader": {"version": "0.19.2+build.1", "build": 1}}
        ]))
        .unwrap();

        let entries = parse_versions(LoaderKind::Quilt, &payload).unwrap();
        let ordered: Vec<(&str, bool)> = entries
            .iter()
            .map(|e| (e.loader.version.as_str(), e.loader.stable))
            .collect();

        assert_eq!(
            ordered,
            vec![
                ("0.31.0-beta.6", false),
                ("0.30.2", true),
                ("0.30.2-beta.1", false),
                ("0.24.0", true),
                ("0.20.0-beta.10", false),
                ("0.20.0-beta.9", false),
                ("0.19.2+build.1", true),
            ]
        );
    }

    #[test]
    fn fabric_versions_preserve_explicit_stable_flag_and_upstream_order() {
        let payload = serde_json::to_vec(&json!([
            {"loader": {"version": "0.16.10", "stable": false}},
            {"loader": {"version": "0.16.9", "stable": true}}
        ]))
        .unwrap();

        let entries = parse_versions(LoaderKind::Fabric, &payload).unwrap();
        let ordered: Vec<(&str, bool)> = entries
            .iter()
            .map(|e| (e.loader.version.as_str(), e.loader.stable))
            .collect();

        assert_eq!(ordered, vec![("0.16.10", false), ("0.16.9", true)]);
    }
}
