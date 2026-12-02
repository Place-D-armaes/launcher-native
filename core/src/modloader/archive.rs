use crate::utils::{
    cancellation::Cancellation,
    files::{self, directory::Directory},
};

use super::error::{ModloaderError, Result};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
};

pub(super) async fn stage_embedded_libraries(
    source: &std::sync::Arc<Directory>,
    child: &'static str,
    destination: std::sync::Arc<Directory>,
    cancel: &Cancellation,
) -> Result<()> {
    let token = cancel.clone();
    let source = source.clone();
    let result = async_std::task::spawn_blocking(move || {
        if let Some(source) = source.open_optional(Path::new(child))? {
            files::placement::copy_tree_replace_in(source, destination, &token)?;
        }
        Ok::<_, std::io::Error>(())
    })
    .await;
    cancel.check()?;
    Ok(result?)
}

fn zip_error(e: impl std::fmt::Display) -> ModloaderError {
    ModloaderError::Invalid(e.to_string())
}

fn name(raw: &str) -> Result<PathBuf> {
    if raw.contains('\\') {
        return Err(zip_error("backslash in ZIP entry"));
    }

    let path = PathBuf::from(raw.trim_end_matches('/'));
    files::relative(&path)?;

    Ok(path)
}

#[cfg(test)]
pub fn read(archive: &Path, resource: &str, limit: u64) -> Result<Vec<u8>> {
    read_from(
        &mut zip::ZipArchive::new(fs::File::open(archive)?)?,
        resource,
        limit,
    )
}

pub(super) fn read_from(
    zip: &mut zip::ZipArchive<fs::File>,
    resource: &str,
    limit: u64,
) -> Result<Vec<u8>> {
    let entry = resource.strip_prefix('/').unwrap_or(resource);
    name(entry)?;
    let mut file = zip.by_name(entry)?;
    let mut bytes = Vec::new();

    file.by_ref()
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(zip_error("ZIP entry too large"));
    }

    Ok(bytes)
}

#[cfg(test)]
pub fn extract(archive: &Path, destination: &Path, excludes: &[String]) -> Result<()> {
    fs::create_dir_all(destination)?;
    extract_in(archive, &Directory::open(destination)?, excludes)
}

/// Extract into a directory the caller already holds open.
pub(crate) fn extract_in(
    archive: &Path,
    destination: &std::sync::Arc<Directory>,
    excludes: &[String],
) -> Result<()> {
    extract_open_file(&fs::File::open(archive)?, destination, excludes)
}

/// Extract from the open file already inspected by the caller.
pub(crate) fn extract_open_file(
    archive: &fs::File,
    destination: &std::sync::Arc<Directory>,
    excludes: &[String],
) -> Result<()> {
    extract_from(&mut zip::ZipArchive::new(archive)?, destination, excludes)
}

pub(super) fn extract_from<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
    destination: &std::sync::Arc<Directory>,
    excludes: &[String],
) -> Result<()> {
    const MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
    const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;

    if zip.len() > 20_000 {
        return Err(zip_error("too many ZIP entries"));
    }

    let mut seen = HashSet::new();
    let excludes_lower: Vec<String> = excludes
        .iter()
        .map(|prefix| prefix.to_lowercase())
        .collect();
    let mut total = 0u64;
    let mut remaining = MAX_BYTES;

    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        let relative = name(entry.name())?;
        let key = relative.to_string_lossy().to_lowercase();

        if !seen.insert(key) {
            return Err(zip_error("duplicate ZIP entry"));
        }

        if entry.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
            return Err(zip_error("ZIP symlink"));
        }

        total = total
            .checked_add(entry.size())
            .ok_or_else(|| zip_error("ZIP size overflow"))?;

        if total > MAX_BYTES {
            return Err(zip_error("ZIP expands beyond limit"));
        }

        let entry_name_lower = entry.name().to_lowercase();
        if excludes_lower
            .iter()
            .any(|prefix| entry_name_lower.starts_with(prefix))
        {
            continue;
        }

        if entry.is_dir() {
            destination.create_relative(&relative)?;
            continue;
        }

        let parent = destination.create_entry_parent(&relative)?;
        let name = relative
            .file_name()
            .ok_or_else(|| zip_error("entry has no filename"))?;
        parent.with_staged_file(
            |output| -> Result<()> {
                let limit = remaining.min(MAX_ENTRY_BYTES);
                let copied = std::io::copy(&mut entry.by_ref().take(limit), output)?;
                if entry.read(&mut [0; 1])? != 0 {
                    return Err(zip_error(
                        "ZIP output exceeds the file or archive byte limit",
                    ));
                }
                remaining -= copied;
                output.flush()?;
                Ok(())
            },
            |staged, ()| {
                staged.replace(&parent, name)?;
                Ok(())
            },
        )?;
    }

    Ok(())
}

pub(crate) fn validate_main_class(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '@'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'.'))
        && name.split('.').all(|segment| !segment.is_empty())
}

pub(super) fn main_class(jar: fs::File) -> Result<String> {
    let mut zip = zip::ZipArchive::new(jar)?;
    let raw = String::from_utf8(read_from(&mut zip, "META-INF/MANIFEST.MF", 1024 * 1024)?)
        .map_err(zip_error)?;
    let mut lines: Vec<String> = Vec::new();

    for line in raw.lines() {
        if line.is_empty() {
            break;
        }

        if let Some(continuation) = line.strip_prefix(' ') {
            lines
                .last_mut()
                .ok_or_else(|| zip_error("invalid JAR manifest continuation"))?
                .push_str(continuation);
        } else {
            lines.push(line.into());
        }
    }

    let class = lines
        .into_iter()
        .find_map(|line| {
            line.split_once(':').and_then(|(key, value)| {
                key.eq_ignore_ascii_case("Main-Class")
                    .then(|| value.trim().to_owned())
            })
        })
        .filter(|s| !s.is_empty())
        .ok_or_else(|| zip_error("processor JAR has no Main-Class"))?;

    if !validate_main_class(&class) {
        return Err(zip_error("invalid processor Main-Class"));
    }

    Ok(class)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merging_archives_replaces_the_directory_entry_without_changing_linked_bytes() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("natives");
        let previous = root.path().join("previous");
        fs::create_dir_all(destination.join("nested")).unwrap();
        fs::write(&previous, b"previous").unwrap();
        let output = destination.join("nested/library");
        fs::hard_link(&previous, &output).unwrap();
        let archive = root.path().join("natives.jar");
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file("nested/library", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"new library").unwrap();
        zip.finish().unwrap();

        extract(&archive, &destination, &[]).unwrap();

        assert_eq!(fs::read(previous).unwrap(), b"previous");
        assert_eq!(fs::read(output).unwrap(), b"new library");
    }
}
