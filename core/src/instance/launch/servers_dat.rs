use std::{
    io::{self, Cursor, Read},
    path::Path,
};

use super::identity::ServerTarget;

const MAX_SERVERS_DAT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_NBT_DEPTH: usize = 64;

const TAG_END: u8 = 0;
const TAG_BYTE: u8 = 1;
const TAG_SHORT: u8 = 2;
const TAG_INT: u8 = 3;
const TAG_LONG: u8 = 4;
const TAG_FLOAT: u8 = 5;
const TAG_DOUBLE: u8 = 6;
const TAG_BYTE_ARRAY: u8 = 7;
const TAG_STRING: u8 = 8;
const TAG_LIST: u8 = 9;
const TAG_COMPOUND: u8 = 10;
const TAG_INT_ARRAY: u8 = 11;
const TAG_LONG_ARRAY: u8 = 12;

#[derive(Debug, Clone, PartialEq)]
enum NbtValue {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float([u8; 4]),
    Double([u8; 8]),
    ByteArray(Vec<i8>),
    String(Vec<u8>),
    List { elem_tag: u8, items: Vec<NbtValue> },
    Compound(Vec<(Vec<u8>, NbtValue)>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

impl NbtValue {
    fn tag_id(&self) -> u8 {
        match self {
            Self::Byte(_) => TAG_BYTE,
            Self::Short(_) => TAG_SHORT,
            Self::Int(_) => TAG_INT,
            Self::Long(_) => TAG_LONG,
            Self::Float(_) => TAG_FLOAT,
            Self::Double(_) => TAG_DOUBLE,
            Self::ByteArray(_) => TAG_BYTE_ARRAY,
            Self::String(_) => TAG_STRING,
            Self::List { .. } => TAG_LIST,
            Self::Compound(_) => TAG_COMPOUND,
            Self::IntArray(_) => TAG_INT_ARRAY,
            Self::LongArray(_) => TAG_LONG_ARRAY,
        }
    }
}

/// Inserts or updates `server` in `<game_dir>/servers.dat` while preserving existing entries.
pub(crate) async fn ensure_server_entry(game_dir: &Path, server: &ServerTarget) -> io::Result<()> {
    let game_dir = game_dir.to_path_buf();
    let server = server.clone();
    async_std::task::spawn_blocking(move || ensure_server_entry_sync(&game_dir, &server)).await
}

fn ensure_server_entry_sync(game_dir: &Path, server: &ServerTarget) -> io::Result<()> {
    std::fs::create_dir_all(game_dir)?;
    let path = game_dir.join("servers.dat");

    let existing = match std::fs::OpenOptions::new().read(true).open(&path) {
        Ok(file) => {
            let meta = file.metadata()?;
            if meta.len() > MAX_SERVERS_DAT_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "servers.dat exceeds size limit",
                ));
            }
            let mut bytes = Vec::with_capacity(meta.len() as usize);
            file.take(MAX_SERVERS_DAT_BYTES + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_SERVERS_DAT_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "servers.dat exceeds size limit",
                ));
            }
            Some(bytes)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };

    let (root_name, mut root_fields) = match existing {
        Some(bytes) if !bytes.is_empty() => parse_root_compound(&bytes)?,
        _ => (Vec::new(), Vec::new()),
    };

    upsert_server_field(&mut root_fields, server);

    let mut encoded = Vec::new();
    write_root_compound(&mut encoded, &root_name, &root_fields)?;

    let mut tmp = tempfile::NamedTempFile::new_in(game_dir)?;
    io::Write::write_all(&mut tmp, &encoded)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&path).map_err(|error| error.error)?;
    Ok(())
}

fn upsert_server_field(root_fields: &mut Vec<(Vec<u8>, NbtValue)>, server: &ServerTarget) {
    let address = server.address();
    let display_name = server.name().unwrap_or(&address).to_owned();

    let list_pos = root_fields
        .iter()
        .position(|(name, _)| name.as_slice() == b"servers");

    let entries = match list_pos {
        Some(index) => match &mut root_fields[index].1 {
            NbtValue::List { elem_tag, items } => {
                *elem_tag = TAG_COMPOUND;
                items
            }
            slot => {
                *slot = NbtValue::List {
                    elem_tag: TAG_COMPOUND,
                    items: Vec::new(),
                };
                match slot {
                    NbtValue::List { items, .. } => items,
                    _ => unreachable!(),
                }
            }
        },
        None => {
            root_fields.push((
                b"servers".to_vec(),
                NbtValue::List {
                    elem_tag: TAG_COMPOUND,
                    items: Vec::new(),
                },
            ));
            let last = root_fields.len() - 1;
            match &mut root_fields[last].1 {
                NbtValue::List { items, .. } => items,
                _ => unreachable!(),
            }
        }
    };

    let matched_index = entries
        .iter()
        .position(|item| compound_matches_ip(item, server, &address))
        .or_else(|| {
            server.name().and_then(|name| {
                entries
                    .iter()
                    .position(|item| compound_matches_name(item, name))
            })
        });

    if let Some(index) = matched_index {
        if let NbtValue::Compound(fields) = &mut entries[index] {
            set_string_field(fields, b"ip", address.as_bytes());
            if server.name().is_some() {
                set_string_field(fields, b"name", display_name.as_bytes());
            }
        }
    } else {
        entries.insert(
            0,
            NbtValue::Compound(vec![
                (
                    b"name".to_vec(),
                    NbtValue::String(display_name.into_bytes()),
                ),
                (b"ip".to_vec(), NbtValue::String(address.into_bytes())),
            ]),
        );
    }
}

fn compound_matches_ip(value: &NbtValue, server: &ServerTarget, full_address: &str) -> bool {
    let Some(existing_ip) = get_string_field(value, b"ip") else {
        return false;
    };
    if existing_ip.eq_ignore_ascii_case(full_address) {
        return true;
    }
    if server.port() == 25565 {
        if existing_ip.eq_ignore_ascii_case(server.host()) {
            return true;
        }
        if server.host().contains(':') {
            let bracketed = format!("[{}]", server.host());
            if existing_ip.eq_ignore_ascii_case(&bracketed) {
                return true;
            }
        }
    }
    false
}

fn compound_matches_name(value: &NbtValue, expected_name: &str) -> bool {
    get_string_field(value, b"name").is_some_and(|name| name == expected_name)
}

fn get_string_field<'a>(value: &'a NbtValue, key: &[u8]) -> Option<&'a str> {
    let NbtValue::Compound(fields) = value else {
        return None;
    };
    fields.iter().find_map(|(field_name, field_value)| {
        (field_name.as_slice() == key).then_some(())?;
        let NbtValue::String(bytes) = field_value else {
            return None;
        };
        std::str::from_utf8(bytes).ok()
    })
}

fn set_string_field(fields: &mut Vec<(Vec<u8>, NbtValue)>, key: &[u8], value: &[u8]) {
    if let Some((_, existing)) = fields.iter_mut().find(|(name, _)| name.as_slice() == key) {
        *existing = NbtValue::String(value.to_vec());
    } else {
        fields.push((key.to_vec(), NbtValue::String(value.to_vec())));
    }
}

fn parse_root_compound(bytes: &[u8]) -> io::Result<(Vec<u8>, Vec<(Vec<u8>, NbtValue)>)> {
    let mut cursor = Cursor::new(bytes);
    let root_tag = read_u8(&mut cursor)?;
    if root_tag != TAG_COMPOUND {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "servers.dat root is not TAG_Compound",
        ));
    }
    let root_name = read_string_bytes(&mut cursor)?;
    let NbtValue::Compound(fields) = read_payload(&mut cursor, TAG_COMPOUND, 0)? else {
        unreachable!();
    };
    Ok((root_name, fields))
}

fn write_root_compound(
    out: &mut Vec<u8>,
    root_name: &[u8],
    fields: &[(Vec<u8>, NbtValue)],
) -> io::Result<()> {
    out.push(TAG_COMPOUND);
    write_string_bytes(out, root_name)?;
    write_compound_body(out, fields)
}

fn read_payload(cursor: &mut Cursor<&[u8]>, tag: u8, depth: usize) -> io::Result<NbtValue> {
    if depth > MAX_NBT_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "NBT nesting limit exceeded",
        ));
    }
    match tag {
        TAG_BYTE => Ok(NbtValue::Byte(read_u8(cursor)? as i8)),
        TAG_SHORT => Ok(NbtValue::Short(i16::from_be_bytes(read_exact(cursor)?))),
        TAG_INT => Ok(NbtValue::Int(i32::from_be_bytes(read_exact(cursor)?))),
        TAG_LONG => Ok(NbtValue::Long(i64::from_be_bytes(read_exact(cursor)?))),
        TAG_FLOAT => Ok(NbtValue::Float(read_exact(cursor)?)),
        TAG_DOUBLE => Ok(NbtValue::Double(read_exact(cursor)?)),
        TAG_BYTE_ARRAY => {
            let len = read_len(cursor)?;
            let mut items = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                items.push(read_u8(cursor)? as i8);
            }
            Ok(NbtValue::ByteArray(items))
        }
        TAG_STRING => Ok(NbtValue::String(read_string_bytes(cursor)?)),
        TAG_LIST => {
            let elem_tag = read_u8(cursor)?;
            let len = read_len(cursor)?;
            let mut items = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                if elem_tag == TAG_END {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "non-empty TAG_List with TAG_End elements",
                    ));
                }
                items.push(read_payload(cursor, elem_tag, depth + 1)?);
            }
            Ok(NbtValue::List { elem_tag, items })
        }
        TAG_COMPOUND => {
            let mut fields = Vec::new();
            loop {
                let child_tag = read_u8(cursor)?;
                if child_tag == TAG_END {
                    break;
                }
                let name = read_string_bytes(cursor)?;
                let value = read_payload(cursor, child_tag, depth + 1)?;
                fields.push((name, value));
            }
            Ok(NbtValue::Compound(fields))
        }
        TAG_INT_ARRAY => {
            let len = read_len(cursor)?;
            let mut items = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                items.push(i32::from_be_bytes(read_exact(cursor)?));
            }
            Ok(NbtValue::IntArray(items))
        }
        TAG_LONG_ARRAY => {
            let len = read_len(cursor)?;
            let mut items = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                items.push(i64::from_be_bytes(read_exact(cursor)?));
            }
            Ok(NbtValue::LongArray(items))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown NBT tag {tag}"),
        )),
    }
}

fn write_payload(out: &mut Vec<u8>, value: &NbtValue) -> io::Result<()> {
    match value {
        NbtValue::Byte(v) => out.push(*v as u8),
        NbtValue::Short(v) => out.extend_from_slice(&v.to_be_bytes()),
        NbtValue::Int(v) => out.extend_from_slice(&v.to_be_bytes()),
        NbtValue::Long(v) => out.extend_from_slice(&v.to_be_bytes()),
        NbtValue::Float(bytes) => out.extend_from_slice(bytes),
        NbtValue::Double(bytes) => out.extend_from_slice(bytes),
        NbtValue::ByteArray(items) => {
            write_len(out, items.len())?;
            out.extend(items.iter().map(|v| *v as u8));
        }
        NbtValue::String(bytes) => write_string_bytes(out, bytes)?,
        NbtValue::List { elem_tag, items } => {
            let effective_tag = if items.is_empty() {
                *elem_tag
            } else {
                items[0].tag_id()
            };
            out.push(effective_tag);
            write_len(out, items.len())?;
            for item in items {
                if item.tag_id() != effective_tag {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "heterogeneous NBT TAG_List",
                    ));
                }
                write_payload(out, item)?;
            }
        }
        NbtValue::Compound(fields) => write_compound_body(out, fields)?,
        NbtValue::IntArray(items) => {
            write_len(out, items.len())?;
            for item in items {
                out.extend_from_slice(&item.to_be_bytes());
            }
        }
        NbtValue::LongArray(items) => {
            write_len(out, items.len())?;
            for item in items {
                out.extend_from_slice(&item.to_be_bytes());
            }
        }
    }
    Ok(())
}

fn write_compound_body(out: &mut Vec<u8>, fields: &[(Vec<u8>, NbtValue)]) -> io::Result<()> {
    for (name, value) in fields {
        out.push(value.tag_id());
        write_string_bytes(out, name)?;
        write_payload(out, value)?;
    }
    out.push(TAG_END);
    Ok(())
}

fn read_u8(cursor: &mut Cursor<&[u8]>) -> io::Result<u8> {
    let mut byte = [0u8; 1];
    cursor.read_exact(&mut byte)?;
    Ok(byte[0])
}

fn read_exact<const N: usize>(cursor: &mut Cursor<&[u8]>) -> io::Result<[u8; N]> {
    let mut buf = [0u8; N];
    cursor.read_exact(&mut buf)?;
    Ok(buf)
}

fn read_len(cursor: &mut Cursor<&[u8]>) -> io::Result<usize> {
    let raw = i32::from_be_bytes(read_exact(cursor)?);
    if raw < 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "negative NBT array/list length",
        ));
    }
    Ok(raw as usize)
}

fn write_len(out: &mut Vec<u8>, len: usize) -> io::Result<()> {
    let raw = i32::try_from(len)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "NBT length exceeds i32::MAX"))?;
    out.extend_from_slice(&raw.to_be_bytes());
    Ok(())
}

fn read_string_bytes(cursor: &mut Cursor<&[u8]>) -> io::Result<Vec<u8>> {
    let len = u16::from_be_bytes(read_exact(cursor)?) as usize;
    let mut bytes = vec![0u8; len];
    cursor.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn write_string_bytes(out: &mut Vec<u8>, bytes: &[u8]) -> io::Result<()> {
    let len = u16::try_from(bytes.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "NBT string length exceeds u16::MAX",
        )
    })?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_servers(path: &Path) -> Vec<(String, String, Option<i8>)> {
        let bytes = std::fs::read(path).unwrap();
        let (_, fields) = parse_root_compound(&bytes).unwrap();
        let servers = fields
            .iter()
            .find_map(|(k, v)| (k.as_slice() == b"servers").then_some(v))
            .unwrap();
        let NbtValue::List { items, .. } = servers else {
            panic!("servers is not a list");
        };
        items
            .iter()
            .map(|entry| {
                let name = get_string_field(entry, b"name").unwrap().to_owned();
                let ip = get_string_field(entry, b"ip").unwrap().to_owned();
                let accept = match entry {
                    NbtValue::Compound(fields) => fields.iter().find_map(|(k, v)| {
                        (k.as_slice() == b"acceptTextures").then_some(())?;
                        match v {
                            NbtValue::Byte(b) => Some(*b),
                            _ => None,
                        }
                    }),
                    _ => None,
                };
                (name, ip, accept)
            })
            .collect()
    }

    #[test]
    fn creates_new_servers_dat_with_server_entry() {
        let temp = tempfile::tempdir().unwrap();
        let server = ServerTarget::new("95.31.3.201", 25565)
            .unwrap()
            .with_name("Ванилла");
        ensure_server_entry_sync(temp.path(), &server).unwrap();

        let entries = read_servers(&temp.path().join("servers.dat"));
        assert_eq!(
            entries,
            vec![("Ванилла".to_owned(), "95.31.3.201:25565".to_owned(), None)]
        );
    }

    #[test]
    fn preserves_existing_servers_and_extra_tags_without_duplicating() {
        let temp = tempfile::tempdir().unwrap();
        let initial = NbtValue::Compound(vec![(
            b"servers".to_vec(),
            NbtValue::List {
                elem_tag: TAG_COMPOUND,
                items: vec![
                    NbtValue::Compound(vec![
                        (b"name".to_vec(), NbtValue::String(b"Old Name".to_vec())),
                        (b"ip".to_vec(), NbtValue::String(b"mc.example.com".to_vec())),
                        (b"acceptTextures".to_vec(), NbtValue::Byte(1)),
                    ]),
                    NbtValue::Compound(vec![
                        (b"name".to_vec(), NbtValue::String(b"Other".to_vec())),
                        (
                            b"ip".to_vec(),
                            NbtValue::String(b"other.local:25566".to_vec()),
                        ),
                    ]),
                ],
            },
        )]);
        let mut raw = Vec::new();
        let NbtValue::Compound(fields) = initial else {
            unreachable!();
        };
        write_root_compound(&mut raw, b"", &fields).unwrap();
        std::fs::write(temp.path().join("servers.dat"), raw).unwrap();

        let updated = ServerTarget::new("mc.example.com", 25565)
            .unwrap()
            .with_name("Place D'armes");
        ensure_server_entry_sync(temp.path(), &updated).unwrap();

        let entries = read_servers(&temp.path().join("servers.dat"));
        assert_eq!(
            entries,
            vec![
                (
                    "Place D'armes".to_owned(),
                    "mc.example.com:25565".to_owned(),
                    Some(1)
                ),
                ("Other".to_owned(), "other.local:25566".to_owned(), None),
            ]
        );
    }

    #[test]
    fn inserts_new_server_at_top_and_updates_ip_when_name_matches() {
        let temp = tempfile::tempdir().unwrap();
        let first = ServerTarget::new("play.old.invalid", 25565)
            .unwrap()
            .with_name("Ванилла");
        ensure_server_entry_sync(temp.path(), &first).unwrap();

        let second = ServerTarget::new("play.other.invalid", 25566)
            .unwrap()
            .with_name("Второй");
        ensure_server_entry_sync(temp.path(), &second).unwrap();

        let rotated = ServerTarget::new("play.new.invalid", 25577)
            .unwrap()
            .with_name("Ванилла");
        ensure_server_entry_sync(temp.path(), &rotated).unwrap();

        let entries = read_servers(&temp.path().join("servers.dat"));
        assert_eq!(
            entries,
            vec![
                (
                    "Второй".to_owned(),
                    "play.other.invalid:25566".to_owned(),
                    None
                ),
                (
                    "Ванилла".to_owned(),
                    "play.new.invalid:25577".to_owned(),
                    None
                ),
            ]
        );
    }
}
