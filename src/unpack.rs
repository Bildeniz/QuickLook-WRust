//! Metadata-only readers, run in the disposable decoder process.
use flate2::read::{DeflateDecoder, MultiGzDecoder};
use rusty_quicklook::archive::*;
use std::io::{Cursor, Read};

const EXPANDED: usize = 32 * 1024 * 1024;
const NESTED: usize = 4 * 1024 * 1024;
#[derive(Default)]
struct Builder {
    list: Listing,
    names: usize,
    seen: usize,
    nested: usize,
}

impl Builder {
    fn add(&mut self, path: &str, size: u64, kind: Kind) -> bool {
        self.seen += 1;
        if self.seen > COUNT || self.names + path.len() > NAMES {
            self.list.limited = true;
            return false;
        }
        if path_parts(path).is_none() {
            self.list.skipped += 1;
            return true;
        }
        self.names += path.len();
        self.list.locked |= kind == Kind::Locked;
        self.list.items.push((path.into(), size, kind));
        true
    }

    fn zip(&mut self, data: &[u8], prefix: &str) -> Option<()> {
        use rawzip::CompressionMethod;
        let archive = rawzip::ZipArchive::from_slice(data).ok()?;
        let mut entries = archive.entries();
        let mut count = 0;
        while let Some(entry) = entries.next_entry().ok()? {
            count += 1;
            let raw = entry.file_path();
            let name = String::from_utf8_lossy(raw.as_bytes());
            if !prefix.is_empty() && path_parts(&name).is_none() {
                if !self.add(&name, 0, Kind::File) {
                    break;
                }
                continue;
            }
            let path = format!("{prefix}{name}");
            let size = entry.uncompressed_size_hint();
            let locked = entry.flags().is_encrypted() || entry.flags().has_strong_encryption();
            let kind = if entry.is_dir() {
                Kind::Folder
            } else if locked {
                Kind::Locked
            } else {
                Kind::File
            };
            let before = self.list.items.len();
            if !self.add(&path, size, kind) {
                return Some(());
            }
            if kind != Kind::File
                || self.list.items.len() == before
                || !prefix.is_empty()
                || size > NESTED as u64
                || self.nested + size as usize > NESTED * 2
                || !name.to_ascii_lowercase().ends_with(".zip")
            {
                continue;
            }
            self.nested += size as usize;
            let Ok(local) = archive.get_entry(entry.wayfinder()) else {
                continue;
            };
            let nested = match entry.compression_method() {
                CompressionMethod::STORE => {
                    bounded(local.verifying_reader(local.data()), size as usize)
                }
                CompressionMethod::DEFLATE => bounded(
                    local.verifying_reader(DeflateDecoder::new(local.data())),
                    size as usize,
                ),
                _ => None,
            };
            if let Some(nested) = nested {
                let previous = self.list.items.len();
                if self.zip(&nested, &format!("{path}/")).is_some() {
                    self.list.items[before].2 = Kind::Nested;
                } else {
                    self.list.items.truncate(previous)
                }
            }
            if self.list.limited {
                break;
            }
        }
        (self.list.limited || count == archive.entries_hint()).then_some(())
    }

    fn tar(&mut self, data: &[u8]) -> Option<()> {
        if data.len() < 512 {
            return None;
        }
        let mut ar = tar::Archive::new(data);
        for item in ar.entries().ok()? {
            let item = item.ok()?;
            if item.raw_file_position().checked_add(item.size())? > data.len() as u64 {
                return None;
            }
            let ty = item.header().entry_type();
            let kind = if ty.is_dir() {
                Kind::Folder
            } else if ty.is_file() {
                Kind::File
            } else {
                Kind::Link
            };
            let path = item.path_bytes();
            if !self.add(&String::from_utf8_lossy(&path), item.size(), kind) {
                break;
            }
        }
        Some(())
    }

    fn read(&mut self, data: &[u8], ext: &str) -> Option<()> {
        match ext {
            "zip.001" | "7z.001" | "z01" | "r00" => self.list.split = true,
            "tar" | "cbt" => self.tar(data)?,
            "gz" | "tgz" | "xz" | "bz2" => {
                let bytes = match ext {
                    "xz" => bounded(lzma_rust2::XzReader::new(data, true), EXPANDED),
                    "bz2" => bounded(bzip2::read::MultiBzDecoder::new(data), EXPANDED),
                    _ => bounded(MultiGzDecoder::new(data), EXPANDED),
                }?;
                if ext == "tgz" || bytes.get(257..262) == Some(b"ustar") {
                    self.tar(&bytes)?
                } else if bytes.starts_with(b"PK\x03\x04") {
                    self.zip(&bytes, "")?
                } else {
                    self.add("Compressed stream", bytes.len() as u64, Kind::File);
                }
            }
            "7z" | "cb7" => {
                use sevenz_rust2::{Archive, EncoderMethod, Error, Password};
                match Archive::read(&mut Cursor::new(data), &Password::empty()) {
                    Ok(ar) => {
                        for (index, item) in ar.files.iter().enumerate() {
                            let encrypted = ar
                                .stream_map
                                .file_block_index
                                .get(index)
                                .copied()
                                .flatten()
                                .and_then(|block| ar.blocks.get(block))
                                .is_some_and(|block| {
                                    block.coders.iter().any(|coder| {
                                        coder.encoder_method_id() == EncoderMethod::ID_AES256_SHA256
                                    })
                                });
                            let kind = if item.is_directory() {
                                Kind::Folder
                            } else if encrypted {
                                Kind::Locked
                            } else {
                                Kind::File
                            };
                            if !self.add(item.name(), item.size(), kind) {
                                break;
                            }
                        }
                    }
                    // The metadata-only build omits the AES decoder. An encrypted
                    // header reports the missing codec before it asks for a password.
                    Err(Error::UnsupportedCompressionMethod(name))
                        if name == EncoderMethod::AES256_SHA256.name() =>
                    {
                        self.list.locked = true
                    }
                    Err(Error::PasswordRequired | Error::MaybeBadPassword(_)) => {
                        self.list.locked = true
                    }
                    Err(_) => return None,
                }
            }
            "cfb" => {
                let ar = cfb::CompoundFile::open(Cursor::new(data)).ok()?;
                for item in ar.walk().skip(1) {
                    if !self.add(
                        item.path()
                            .to_string_lossy()
                            .trim_start_matches(['/', '\\']),
                        item.len(),
                        if item.is_storage() {
                            Kind::Folder
                        } else {
                            Kind::File
                        },
                    ) {
                        break;
                    }
                }
            }
            "asar" => {
                let len = le32(data, 12)? as usize;
                if len > REPLY {
                    return None;
                }
                let root = serde_json::from_slice(data.get(16..16 + len)?).ok()?;
                self.asar(&root, "", 0)?;
            }
            "pak" => {
                if le32(data, 0)? != 5 {
                    return None;
                }
                let count = le16(data, 8)? as usize;
                for i in 0..count {
                    let pos = 12 + i * 6;
                    let id = le16(data, pos)?;
                    let offset = le32(data, pos + 2)?;
                    let end = le32(data, pos + 8)?;
                    if end as usize > data.len() {
                        return None;
                    }
                    if !self.add(
                        &format!("Resource {id}"),
                        end.checked_sub(offset)?.into(),
                        Kind::File,
                    ) {
                        break;
                    }
                }
            }
            "rar" | "cbr" => self.rar(data)?,
            _ => {
                let split = data.starts_with(b"PK\x07\x08")
                    || data
                        .windows(4)
                        .rposition(|sig| sig == b"PK\x05\x06")
                        .is_some_and(|at| {
                            le16(data, at + 4).is_some_and(|n| n > 0 && n < u16::MAX)
                        });
                if split {
                    self.list.split = true
                } else {
                    self.zip(data, "")?
                }
            }
        }
        Some(())
    }
    fn asar(&mut self, node: &serde_json::Value, prefix: &str, depth: usize) -> Option<()> {
        if depth >= DEPTH {
            self.list.limited = true;
            return Some(());
        }
        for (name, item) in node.get("files")?.as_object()? {
            if !prefix.is_empty() && path_parts(name).is_none() {
                if !self.add(name, 0, Kind::File) {
                    break;
                }
                continue;
            }
            let path = format!("{prefix}{name}");
            let kind = if item.get("files").is_some() {
                Kind::Folder
            } else if item.get("link").is_some() {
                Kind::Link
            } else {
                Kind::File
            };
            if !self.add(
                &path,
                item.get("size").and_then(|n| n.as_u64()).unwrap_or(0),
                kind,
            ) {
                break;
            }
            if kind == Kind::Folder {
                self.asar(item, &format!("{path}/"), depth + 1)?
            }
            if self.list.limited {
                break;
            }
        }
        Some(())
    }
}
fn bounded(reader: impl Read, limit: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= limit).then_some(bytes)
}
fn le16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}
fn le32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}
pub fn list(data: &[u8], ext: &str) -> Option<Vec<u8>> {
    let mut b = Builder::default();
    b.read(data, ext)?;
    let mut bytes = serde_json::to_vec(&b.list).ok()?;
    while bytes.len() > REPLY {
        b.list.limited = true;
        b.list.items.truncate(b.list.items.len() / 2);
        bytes = serde_json::to_vec(&b.list).ok()?;
    }
    Some(bytes)
}

fn vint(data: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..63).step_by(7) {
        let (&byte, rest) = data.split_first()?;
        *data = rest;
        value |= u64::from(byte & 127) << shift;
        if byte & 128 == 0 {
            return Some(value);
        }
    }
    None
}

impl Builder {
    // RAR headers only. Never follow a volume name or unpack a member.
    fn rar(&mut self, data: &[u8]) -> Option<()> {
        if let Some(mut rest) = data.strip_prefix(b"Rar!\x1a\x07\x01\0") {
            loop {
                let mut header = rest.get(4..)?;
                let length = usize::try_from(vint(&mut header)?).ok()?;
                let (mut body, tail) = header.split_at_checked(length)?;
                let ty = vint(&mut body)?;
                let flags = vint(&mut body)?;
                let extra = if flags & 1 != 0 {
                    vint(&mut body)? as usize
                } else {
                    0
                };
                let packed = if flags & 2 != 0 {
                    vint(&mut body)? as usize
                } else {
                    0
                };
                match ty {
                    1 => self.list.split |= vint(&mut body)? & 1 != 0,
                    2 => {
                        self.list.split |= flags & 24 != 0;
                        let attr = vint(&mut body)?;
                        let size = vint(&mut body)?;
                        vint(&mut body)?;
                        body = body.get(4 * (attr & 6).count_ones() as usize..)?;
                        for _ in 0..2 {
                            vint(&mut body)?;
                        }
                        let n = vint(&mut body)? as usize;
                        let name = std::str::from_utf8(body.get(..n)?).ok()?;
                        let mut fields = body.get(body.len().checked_sub(extra)?..)?;
                        let mut kind = if attr & 1 != 0 {
                            Kind::Folder
                        } else {
                            Kind::File
                        };
                        while !fields.is_empty() {
                            let len = vint(&mut fields)? as usize;
                            let (mut field, tail) = fields.split_at_checked(len)?;
                            if vint(&mut field)? == 1 {
                                kind = Kind::Locked
                            }
                            fields = tail;
                        }
                        if !self.add(name, size, kind) {
                            return Some(());
                        }
                    }
                    4 => {
                        self.list.locked = true;
                        return Some(());
                    }
                    5 => return Some(()),
                    _ => {}
                }
                rest = tail.get(packed..)?;
            }
        }
        let mut rest = data.strip_prefix(b"Rar!\x1a\x07\0")?;
        loop {
            let flags = le16(rest, 3)?;
            let (header, tail) = rest.split_at_checked(le16(rest, 5)? as usize)?;
            let ty = *header.get(2)?;
            let mut packed = if flags & 0x8000 != 0 {
                u64::from(le32(header, 7)?)
            } else {
                0
            };
            match ty {
                0x73 => {
                    self.list.split |= flags & 1 != 0;
                    if flags & 128 != 0 {
                        self.list.locked = true;
                        return Some(());
                    }
                }
                0x74 => {
                    self.list.split |= flags & 3 != 0;
                    let mut size = u64::from(le32(header, 11)?);
                    let start = if flags & 256 != 0 {
                        packed |= u64::from(le32(header, 32)?) << 32;
                        size |= u64::from(le32(header, 36)?) << 32;
                        40
                    } else {
                        32
                    };
                    let bytes = header.get(start..start + usize::from(le16(header, 26)?))?;
                    let name = String::from_utf8_lossy(bytes.split(|b| *b == 0).next()?);
                    let kind = if flags & 4 != 0 {
                        Kind::Locked
                    } else if flags & 224 == 224 {
                        Kind::Folder
                    } else {
                        Kind::File
                    };
                    if !self.add(&name, size, kind) {
                        return Some(());
                    }
                }
                0x7b => return Some(()),
                _ => {}
            }
            rest = tail.get(usize::try_from(packed).ok()?..)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn zip_one(name: &str, data: &[u8]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            name,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        zip.write_all(data).unwrap();
        zip.finish().unwrap().into_inner()
    }
    fn read(bytes: &[u8], ext: &str) -> Listing {
        serde_json::from_slice(&list(bytes, ext).expect("listing")).unwrap()
    }
    #[test]
    fn nested_zip_is_bounded_and_retains_unicode() {
        let inner = zip_one("İç/\"ölçü\".txt", b"123");
        let bytes = zip_one("inner.zip", &inner);
        let out = read(&bytes, "zip");
        assert_eq!(out.items[0].2, Kind::Nested);
        assert_eq!(
            out.items[1],
            ("inner.zip/İç/\"ölçü\".txt".into(), 3, Kind::File)
        );
        let outer = read(&zip_one("next.zip", &bytes), "cbz");
        assert_eq!(outer.items.len(), 2);
        assert_eq!(outer.items[1].2, Kind::File);
        assert!(list(&bytes[..bytes.len() - 18], "zip").is_none());
    }
    #[test]
    fn flags_never_trigger_password_or_volume_io() {
        let mut bytes = zip_one("private.zip", b"opaque");
        let index = bytes.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        bytes[index + 8] |= 1;
        bytes[6] |= 1;
        let out = read(&bytes, "zip");
        assert!(out.locked);
        assert_eq!(out.items[0].2, Kind::Locked);
        assert!(read(b"PK\x07\x08part", "zip").split);
        assert!(read(&bytes, "7z.001").split);
        assert!(read(b"Rar!\x1a\x07\x01\0\0\0\0\0\x02\x04\0", "rar").locked);
    }
    #[test]
    fn tar_and_compressed_tar_preserve_sizes() {
        let mut ar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_cksum();
        ar.append_data(&mut header, "docs/name", "abc".as_bytes())
            .unwrap();
        let bytes = ar.into_inner().unwrap();
        let expected = read(&bytes, "tar");
        assert_eq!(expected.items, [("docs/name".into(), 3, Kind::File)]);
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        gz.write_all(&bytes).unwrap();
        assert_eq!(read(&gz.finish().unwrap(), "tgz").items, expected.items);
        let mut bz = bzip2::write::BzEncoder::new(vec![], bzip2::Compression::fast());
        bz.write_all(&bytes).unwrap();
        assert_eq!(read(&bz.finish().unwrap(), "bz2").items, expected.items);
        assert!(list(&bytes[..513], "tar").is_none());
    }
    #[test]
    fn compound_storage_has_folders_and_streams() {
        let mut ar = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        ar.create_storage("/Docs").unwrap();
        ar.create_stream("/Docs/file")
            .unwrap()
            .write_all(b"123")
            .unwrap();
        let out = read(&ar.into_inner().into_inner(), "cfb");
        assert_eq!(out.items.len(), 2);
        assert_eq!(out.items[0].2, Kind::Folder);
        assert_eq!(out.items[1].1, 3);
    }
    #[test]
    fn package_headers_bound_json_and_resource_offsets() {
        let json = br#"{"files":{"lib":{"files":{"main.js":{"size":17}}}}}"#;
        let mut asar = vec![0; 12];
        asar.extend((json.len() as u32).to_le_bytes());
        asar.extend(json);
        let rows = read(&asar, "asar").items;
        assert_eq!(rows[1], ("lib/main.js".into(), 17, Kind::File));
        assert!(list(&asar[..20], "asar").is_none());
        let mut pak = vec![
            5, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 33, 0, 24, 0, 0, 0, 0, 0, 25, 0, 0, 0, 65,
        ];
        assert_eq!(
            read(&pak, "pak").items[0],
            ("Resource 33".into(), 1, Kind::File)
        );
        pak.pop();
        assert!(list(&pak, "pak").is_none());
    }

    #[test]
    fn listing_budget_and_unsafe_paths() {
        let mut b = Builder::default();
        for name in [
            "../bad",
            "a/../../escape",
            "C:\\bad",
            "/abs",
            "a\0b",
            &"x/".repeat(DEPTH + 1),
        ] {
            b.add(name, 0, Kind::File);
        }
        assert_eq!(b.list.skipped, 6);
        assert!(b.list.items.is_empty());
        for i in 0..=COUNT {
            b.add(&i.to_string(), 0, Kind::File);
        }
        assert!(b.list.limited);
        assert!(b.list.items.len() <= COUNT);
        assert!(bounded(b"too long".as_slice(), 3).is_none());
    }
}
