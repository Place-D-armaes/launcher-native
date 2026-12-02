//! Record-local recovery. Bad records are preserved in place: omitting one from
//! query results never removes its conservative GC root/unknown ownership gate.
use super::{
    ownership::{self, HomeOwner, HOME_MARKER},
    storage, ManagedJavaError, ManagedJavaStage, ManagedRecoveryDiagnostic, Record, Result,
};
use crate::utils::{
    files::{
        self,
        directory::{Directory, EntryKind, FileObservation},
        identity::FileIdentity,
    },
    object_store::{catalog::read_open_regular, ObjectStore},
};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

mod unique_json;

pub(super) struct Report {
    pub records: Vec<Record>,
    pub diagnostics: Vec<ManagedRecoveryDiagnostic>,
}

pub(super) fn diagnostic(path: &Path, error: ManagedJavaError) -> ManagedRecoveryDiagnostic {
    ManagedRecoveryDiagnostic {
        path: path.to_owned(),
        operation: path
            .file_stem()
            .and_then(|name| name.to_str())
            .and_then(|name| Uuid::parse_str(name).ok())
            .filter(|id| {
                path.file_name().and_then(|name| name.to_str()) == Some(&format!("{id}.json"))
            }),
        error: ManagedJavaError::new(
            "recovery_record",
            format!("{}: {}", path.display(), error.diagnostic()),
        ),
    }
}

struct ObservedRecord {
    record: Record,
    bytes: Vec<u8>,
    file: File,
    observation: FileObservation,
}

pub(super) fn decode_in(root: &Path, directory: &Directory, name: &OsStr) -> Result<Record> {
    Ok(observe_record(root, directory, name)?.record)
}

fn observe_record(root: &Path, directory: &Directory, name: &OsStr) -> Result<ObservedRecord> {
    let file = directory.open_file(name).map_err(storage)?;
    let observation = FileObservation::read(&file).map_err(storage)?;
    let bytes = read_open_regular(&file, 1024 * 1024).map_err(storage)?;
    let record = decode_bytes(root, &directory.path().join(name), &bytes)?;
    observation
        .verify(directory, name, &file)
        .map_err(storage)?;
    Ok(ObservedRecord {
        record,
        bytes,
        file,
        observation,
    })
}

pub(super) fn decode_bytes(root: &Path, path: &Path, bytes: &[u8]) -> Result<Record> {
    let json = unique_json::decode(bytes).map_err(storage)?;
    for (body, fields) in [
        (&json, &["snapshot", "home", "owner"][..]),
        (
            &json["snapshot"],
            &[
                "id",
                "created_at",
                "package",
                "stage",
                "downloaded_bytes",
                "total_bytes",
                "runtime_id",
                "error",
            ][..],
        ),
        (
            &json["snapshot"]["package"],
            &[
                "id",
                "version",
                "major",
                "target",
                "image_type",
                "url",
                "size",
                "sha256",
                "format",
            ][..],
        ),
        (&json["snapshot"]["package"]["target"], &["os", "arch"][..]),
    ] {
        if body
            .as_object()
            .is_none_or(|object| object.keys().any(|key| !fields.contains(&key.as_str())))
        {
            return Err(storage("unknown managed operation record schema"));
        }
    }
    let mut record: Record = serde_json::from_value(json).map_err(storage)?;
    let id = record.snapshot.id;
    if path.file_name().and_then(|name| name.to_str()) != Some(&format!("{id}.json")) {
        return Err(storage("invalid managed operation identity or home"));
    }
    if let Some(home) = &mut record.home {
        let portable = crate::java::paths::portable(home).map_err(storage)?;
        if cfg!(windows) && home.to_string_lossy().contains('\\') {
            let package = &record.snapshot.package.id;
            files::portable_name::validate_file_name(package).map_err(storage)?;
            let generation = PathBuf::from("managed").join(package).join(id.to_string());
            if !home.starts_with(generation) {
                return Err(storage(
                    "legacy Windows home does not match operation generation",
                ));
            }
        }
        *home = portable.into();
        files::child(root, home).map_err(storage)?;
    }
    Ok(record)
}

struct ObservedFile {
    directory: Arc<Directory>,
    name: OsString,
    file: File,
    observation: FileObservation,
}

impl ObservedFile {
    fn open(directory: Arc<Directory>, name: &OsStr) -> io::Result<Self> {
        let file = directory.open_file(name)?;
        let observation = FileObservation::read(&file)?;
        Ok(Self {
            directory,
            name: name.into(),
            file,
            observation,
        })
    }

    fn verify(&self) -> io::Result<()> {
        self.observation
            .verify(&self.directory, &self.name, &self.file)
    }
}

struct ObservedLink {
    parent: Arc<Directory>,
    name: OsString,
    target: PathBuf,
    identity: FileIdentity,
}

pub(super) struct ObservedExecutable {
    file: ObservedFile,
    links: Vec<ObservedLink>,
}

impl ObservedExecutable {
    pub(super) fn open(root: &Arc<Directory>, mut relative: PathBuf) -> io::Result<Self> {
        let mut links = Vec::new();
        loop {
            files::relative(&relative).map_err(io::Error::other)?;
            let mut parent = root.clone();
            let mut components = relative.components().peekable();
            let mut resolved = PathBuf::new();
            while let Some(component) = components.next() {
                let name = component.as_os_str();
                match parent.entry_kind(name)? {
                    EntryKind::Regular if components.peek().is_none() => {
                        return Ok(Self {
                            file: ObservedFile::open(parent, name)?,
                            links,
                        });
                    }
                    EntryKind::Directory if components.peek().is_some() => {
                        parent = parent.open_relative(Path::new(name))?;
                        resolved.push(name);
                    }
                    EntryKind::Link if links.len() < 16 => {
                        let (target, identity) = parent.read_link(name)?;
                        let mut path = target.components().peekable();
                        if matches!(path.peek(), Some(Component::CurDir)) {
                            path.next();
                        }
                        while matches!(path.peek(), Some(Component::ParentDir)) {
                            if !resolved.pop() {
                                return Err(io::Error::other(
                                    "managed Java link leaves its generation",
                                ));
                            }
                            path.next();
                        }
                        for component in path {
                            match component {
                                Component::Normal(name) => resolved.push(name),
                                Component::CurDir => (),
                                _ => {
                                    return Err(io::Error::other(
                                        "managed Java link leaves its generation",
                                    ))
                                }
                            }
                        }
                        links.push(ObservedLink {
                            parent,
                            name: name.into(),
                            target,
                            identity,
                        });
                        resolved.extend(components);
                        break;
                    }
                    EntryKind::Directory => return Err(io::ErrorKind::IsADirectory.into()),
                    EntryKind::Regular => return Err(io::ErrorKind::NotADirectory.into()),
                    EntryKind::Link => {
                        return Err(io::Error::other(
                            "managed Java executable has too many links",
                        ))
                    }
                }
            }
            relative = resolved;
        }
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        self.file.verify()?;
        for link in &self.links {
            if link.parent.read_link(&link.name)? != (link.target.clone(), link.identity) {
                return Err(io::Error::other(
                    "managed Java link changed during recovery",
                ));
            }
        }
        Ok(())
    }
}

fn observe_home(
    base: &Arc<Directory>,
    generation: &Path,
    record: &Record,
) -> Result<Option<(ObservedFile, ObservedExecutable)>> {
    let Some(expected_home) = &record.home else {
        return Ok(None);
    };
    if !expected_home.starts_with(generation) {
        return Err(storage("unknown Java home directory in recovery record"));
    }
    let Some(directory) = base.open_optional(generation).map_err(storage)? else {
        return Ok(None);
    };
    let marker = ObservedFile::open(directory, OsStr::new(HOME_MARKER)).map_err(storage)?;
    let owner: HomeOwner =
        serde_json::from_slice(&read_open_regular(&marker.file, 4096).map_err(storage)?)
            .map_err(storage)?;
    owner.validate()?;
    let package = &record.snapshot.package;
    if owner.generation() != generation
        || generation.join(&owner.home) != *expected_home
        || !owner.sha256.eq_ignore_ascii_case(&package.sha256)
        || owner.size != package.size
    {
        return Err(storage("recovered Java home does not match the operation"));
    }
    let executable =
        ObservedExecutable::open(&marker.directory, super::extract::executable(&owner.home))
            .map_err(storage)?;
    marker.verify().map_err(storage)?;
    executable.verify().map_err(storage)?;
    Ok(Some((marker, executable)))
}

fn recover(
    root: &Path,
    base: &Arc<Directory>,
    control: &Arc<Directory>,
    operations: &Directory,
    name: &OsStr,
    observed: &ObservedRecord,
) -> Result<Record> {
    let mut record = observed.record.clone();
    let id = record.snapshot.id;
    let Some(owner) = record.owner.as_ref().filter(|owner| owner.dead(id)) else {
        return Ok(record);
    };
    observed
        .observation
        .verify(operations, name, &observed.file)
        .map_err(storage)?;
    let generation = PathBuf::from("managed")
        .join(&record.snapshot.package.id)
        .join(id.to_string());
    let home = if record.snapshot.stage.is_active() {
        observe_home(base, &generation, &record)?
    } else {
        None
    };

    // Terminal records may still own crash scratch. A malformed home or
    // changed operation must leave its associated staging and record in place.
    if !record.snapshot.stage.is_active() {
        ownership::cleanup_staging_in(root, control, id, owner, true)?;
        return Ok(record);
    }
    record.snapshot.stage = if home.is_some() {
        ManagedJavaStage::AwaitingValidation
    } else {
        ManagedJavaStage::Failed
    };
    record.snapshot.error = if home.is_some() {
        None
    } else {
        Some(ManagedJavaError::new(
            "interrupted",
            "The launcher stopped before installation completed",
        ))
    };

    let identity = FileIdentity::from_handle(&observed.file).map_err(storage)?;
    let bytes = serde_json::to_vec_pretty(&record).map_err(storage)?;
    operations
        .replace_verified_record(name, identity, &bytes, |captured| {
            if read_open_regular(captured, 1024 * 1024)? != observed.bytes {
                return Err(io::Error::other(
                    "Java operation record changed during recovery",
                ));
            }
            if let Some((marker, executable)) = &home {
                marker.verify()?;
                executable.verify()?;
            } else if record.home.is_some() && base.open_optional(&generation)?.is_some() {
                return Err(io::Error::other("Java home appeared during recovery"));
            }
            ownership::cleanup_staging_in(root, control, id, owner, true).map_err(io::Error::other)
        })
        .map_err(storage)?;
    Ok(record)
}

pub(super) fn load(root: &Path) -> Result<Report> {
    let maintenance = ownership::maintenance(root)?;
    #[cfg(test)]
    super::tests::ownership_checkpoint(root, "recovery");
    let control = maintenance.directory();
    let base = Directory::open(
        control
            .path()
            .parent()
            .ok_or_else(|| storage("missing Java root"))?,
    )
    .map_err(storage)?;
    let control_name = control
        .path()
        .file_name()
        .ok_or_else(|| storage("missing Java control name"))?;
    base.verify_file(control_name, control.identity().map_err(storage)?)
        .map_err(storage)?;
    let directory = control
        .create_relative(Path::new("operations"))
        .map_err(storage)?;
    directory.recover_cleanup().map_err(storage)?;
    if let Some(archives) = control.open_optional(Path::new("bytes")).map_err(storage)? {
        ObjectStore::at(archives).sweep_staging().map_err(storage)?;
    }
    let mut report = Report {
        records: Vec::new(),
        diagnostics: Vec::new(),
    };
    for name in directory.entry_names().map_err(storage)? {
        let path = directory.path().join(&name);
        if name == ".locks"
            && directory
                .entry_kind(&name)
                .is_ok_and(|kind| kind == crate::utils::files::directory::EntryKind::Directory)
        {
            continue;
        }
        let observed = match observe_record(root, &directory, &name) {
            Ok(observed) => observed,
            Err(error) => {
                report.diagnostics.push(diagnostic(&path, error));
                continue;
            }
        };
        let record = match recover(root, &base, control, &directory, &name, &observed) {
            Ok(record) => record,
            Err(error) => {
                report.diagnostics.push(diagnostic(&path, error));
                observed.record
            }
        };
        report.records.push(record);
    }
    report
        .diagnostics
        .sort_by(|left, right| left.path.cmp(&right.path));
    Ok(report)
}
