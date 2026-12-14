//! Read-only LiveMaker 3 VF directory. Assets are read in place and never extracted.
use encoding_rs::{GBK, SHIFT_JIS};
use miniz_oxide::inflate::decompress_to_vec_zlib_with_limit;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, String>;

pub const MAX_ASSET: u64 = 128 * 1024 * 1024;
const MAX_NAMES: usize = 4 * 1024 * 1024;
const MAX_ENTRIES: u32 = 65536;
const SEED: u32 = 0x75d6ee39;

#[derive(Debug)]
pub struct Entry {
    pub name: String,
    offset: u64,
    size: u64,
    method: u8,
    flag: u8,
    disk_path: Option<PathBuf>,
}

struct ArchivePart {
    reader: BufReader<File>,
    start: u64,
    len: u64,
}

enum ArchiveBackend {
    Vf(Vec<ArchivePart>),
    Directory,
}

pub struct Archive {
    backend: ArchiveBackend,
    pub version: u32,
    entries: BTreeMap<String, Entry>,
    /// Container path the archive was opened from; its parent is the game folder.
    source: PathBuf,
}

pub fn key(name: &str) -> Result<String> {
    let normalized = name.replace('\\', "/");
    if normalized.contains([':', '\0'])
        || normalized.split('/').any(|c| matches!(c, "" | "." | ".."))
    {
        return Err(format!("Invalid VF member name: {name:?}"));
    }
    Ok(normalized.to_ascii_lowercase())
}

fn read_exact(r: &mut impl Read, buf: &mut [u8]) -> Result<()> {
    r.read_exact(buf)
        .map_err(|e| format!("Reading VF directory: {e}"))
}

fn word(r: &mut impl Read) -> Result<u32> {
    let mut b = [0; 4];
    read_exact(r, &mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn next_key(state: &mut u32) -> u32 {
    *state = state.wrapping_mul(5).wrapping_add(SEED);
    *state
}

/// LiveMaker Pro archive members may be scrambled with the TScramble PRNG.
/// The payload starts with a chunk size and seed, followed by the same chunks
/// in a seed-dependent order. See pylivemaker's scramble.py (GPL reference).
const SCRAMBLE_XOR: u32 = 0xF8EA;
const SCRAMBLE_FACTORS: [u64; 4] = [0x7DD4_FFC7, 0x5D4, 0x6F0, 0x13FB];

struct Scramble {
    state: [u32; 5],
}

impl Scramble {
    fn new(mut seed: u32) -> Self {
        if seed == 0 {
            seed = 0xFFFF_FFFF;
        }
        let mut state = [0u32; 5];
        for slot in &mut state {
            seed ^= seed.wrapping_shl(13);
            seed ^= seed >> 17;
            seed ^= seed.wrapping_shl(5);
            *slot = seed;
        }
        let mut scramble = Self { state };
        for _ in 0..19 {
            scramble.rand();
        }
        scramble
    }

    /// One TScrambleInts step. Products are u64 and the sum wraps modulo 2^64.
    fn rand(&mut self) -> u32 {
        let mixed = (u64::from(self.state[3]))
            .wrapping_mul(SCRAMBLE_FACTORS[0])
            .wrapping_add(u64::from(self.state[2]).wrapping_mul(SCRAMBLE_FACTORS[1]))
            .wrapping_add(u64::from(self.state[1]).wrapping_mul(SCRAMBLE_FACTORS[2]))
            .wrapping_add(u64::from(self.state[0]).wrapping_mul(SCRAMBLE_FACTORS[3]))
            .wrapping_add(u64::from(self.state[4]));
        self.state[4] = (mixed >> 32) as u32;
        self.state[3] = self.state[2];
        self.state[2] = self.state[1];
        self.state[1] = self.state[0];
        self.state[0] = mixed as u32;
        self.state[0]
    }

    fn random(&mut self) -> f64 {
        f64::from(self.rand()) / 4_294_967_296.0
    }

    fn randint(&mut self, low: usize, high: usize) -> usize {
        low + (self.random() * (high - low + 1) as f64) as usize
    }
}

fn scramble_sequence(count: usize, seed: u32) -> Vec<usize> {
    let mut scramble = Scramble::new(seed);
    let mut values: Vec<usize> = (0..count).collect();
    let mut sequence = vec![0; count];
    let mut order = 0;
    while !values.is_empty() {
        let slot = if values.len() == 1 {
            0
        } else {
            scramble.randint(0, values.len() - 2)
        };
        let value = values.remove(slot);
        sequence[value] = order;
        order += 1;
    }
    sequence
}

fn unscramble(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 8 {
        return Ok(data.to_vec());
    }
    let chunk_size = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
    let seed = u32::from_le_bytes(data[4..8].try_into().unwrap());
    if chunk_size == 0 {
        return Err("Invalid LiveMaker Pro scramble chunk size".into());
    }
    let payload = &data[8..];
    if payload.is_empty() {
        return Ok(Vec::new());
    }
    let chunks = payload.len().div_ceil(chunk_size);
    let sequence = scramble_sequence(chunks, seed ^ SCRAMBLE_XOR);
    let mut output = Vec::with_capacity(payload.len());
    for index in sequence {
        let start = index * chunk_size;
        let end = (start + chunk_size).min(payload.len());
        output.extend_from_slice(&payload[start..end]);
    }
    Ok(output)
}

fn open_regular(path: &Path) -> Result<(File, u64)> {
    let mut open = File::options();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = open
        .open(path)
        .map_err(|e| format!("Opening {}: {e}", path.display()))?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("VF container must be a regular file".into());
    }
    Ok((file, metadata.len()))
}

pub(crate) fn sibling(path: &Path, extension: &str) -> Result<Option<std::path::PathBuf>> {
    let expected = path.with_extension(extension);
    let wanted = expected.file_name().ok_or("Missing file name")?;
    let parent = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut found = None;
    for item in std::fs::read_dir(parent).map_err(|e| e.to_string())? {
        let item = item.map_err(|e| e.to_string())?;
        if item.file_name().eq_ignore_ascii_case(wanted) && found.replace(item.path()).is_some() {
            return Err(format!("Ambiguous {extension} companion"));
        }
    }
    Ok(found)
}

/// Discovers sequential split VF volume parts (`.001`, `.002`, ..., `.099`) next
/// to `path`, stopping at the first missing volume number.
pub(crate) fn split_siblings(path: &Path) -> Result<Vec<PathBuf>> {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return Ok(Vec::new());
    };
    let parent = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut dir_entries = Vec::new();
    for item in std::fs::read_dir(parent).map_err(|e| e.to_string())? {
        let item = item.map_err(|e| e.to_string())?;
        dir_entries.push((item.file_name(), item.path()));
    }
    let mut parts = Vec::new();
    for volume in 1u32..=99 {
        let wanted = format!("{stem}.{volume:03}");
        let mut found = None;
        for (file_name, candidate) in &dir_entries {
            if file_name.eq_ignore_ascii_case(&wanted)
                && found.replace(candidate.clone()).is_some()
            {
                return Err(format!("Ambiguous split VF part .{volume:03}"));
            }
        }
        match found {
            Some(part) => parts.push(part),
            None => break,
        }
    }
    Ok(parts)
}

/// Decodes a VF member 64-bit offset pair `(lo, high)` using the directory XOR mask.
///
/// VF 101+ XORs the 64-bit offset with the sign-extended 32-bit `mask` (matching
/// LiveMaker's `Int64 XOR Int32`), supporting archives larger than 4 GiB as well
/// as split `.001`/`.002` volumes. VF 100 only XORs the low 32-bit word.
fn decode_offset(version: u32, lo: u32, high: u32, mask: u32) -> u64 {
    let raw = (u64::from(high) << 32) | u64::from(lo);
    let mask64 = if version >= 101 {
        i64::from(mask as i32) as u64
    } else {
        u64::from(mask)
    };
    raw ^ mask64
}

impl Archive {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_internal(path, false)
    }

    /// Opens a container lazily like [`Archive::open`], but ignores members
    /// whose names are not representable (the engine's `save.dat` stores
    /// thumbnail members named `save:__savescr0.gal`). Read-only callers that
    /// only need the valid members use this; every other path stays strict.
    pub fn open_lenient(path: &Path) -> Result<Self> {
        Self::open_internal(path, true)
    }

    fn open_directory(root: &Path, source: PathBuf, lenient: bool) -> Result<Self> {
        let mut entries = BTreeMap::new();
        let mut stack = vec![(root.to_path_buf(), String::new())];
        while let Some((dir, prefix)) = stack.pop() {
            let mut items = Vec::new();
            for item in std::fs::read_dir(&dir)
                .map_err(|e| format!("Reading LiveMaker project folder {}: {e}", dir.display()))?
            {
                items.push(item.map_err(|e| e.to_string())?);
            }
            items.sort_by_key(|item| item.file_name());
            for item in items {
                let file_type = item.file_type().map_err(|e| e.to_string())?;
                let Some(segment) = item.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let rel = if prefix.is_empty() {
                    segment
                } else {
                    format!("{prefix}/{segment}")
                };
                let full_path = item.path();
                if file_type.is_dir() {
                    if !rel.eq_ignore_ascii_case("livemaker-saves") {
                        stack.push((full_path, rel));
                    }
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }
                let Ok(index) = key(&rel) else {
                    if lenient {
                        continue;
                    }
                    return Err(format!("Invalid project member name: {rel:?}"));
                };
                let size = item.metadata().map_err(|e| e.to_string())?.len();
                entries.insert(
                    index,
                    Entry {
                        name: rel,
                        offset: 0,
                        size,
                        method: 1,
                        flag: 0,
                        disk_path: Some(full_path),
                    },
                );
                if entries.len() > MAX_ENTRIES as usize {
                    return Err("Too many project entries".into());
                }
            }
        }
        Ok(Self {
            backend: ArchiveBackend::Directory,
            version: 0,
            entries,
            source,
        })
    }

    fn open_internal(path: &Path, lenient: bool) -> Result<Self> {
        if path.is_dir() {
            return Self::open_directory(path, path.join("live.lpb"), lenient);
        }
        if path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("live.lpb"))
        {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                return Self::open_directory(parent, path.to_owned(), lenient);
            }
        }
        let ext = path.extension().unwrap_or_default();
        let index = if ext.eq_ignore_ascii_case("dat") {
            sibling(path, "ext")?
        } else if ext.eq_ignore_ascii_case("ext") {
            Some(path.to_owned())
        } else {
            None
        };
        let external = if let Some(index) = &index {
            let data = if ext.eq_ignore_ascii_case("dat") {
                path.to_owned()
            } else {
                sibling(index, "dat")?.ok_or("Missing DAT for external VF index")?
            };
            let (file, size) = open_regular(&data)?;
            Some((data, file, size))
        } else {
            None
        };
        let (file, end) = open_regular(index.as_deref().unwrap_or(path))?;
        let mut r = BufReader::new(file);
        let mut signature = [0; 2];
        read_exact(&mut r, &mut signature)?;
        let (base, limit) = if &signature == b"MZ" && end >= 6 {
            r.seek(SeekFrom::End(-6)).map_err(|e| e.to_string())?;
            let start = u64::from(word(&mut r)?);
            read_exact(&mut r, &mut signature)?;
            if &signature != b"lv" || start >= end - 6 {
                return Err("Missing LiveMaker EXE trailer".into());
            }
            r.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
            read_exact(&mut r, &mut signature)?;
            (start, end - 6)
        } else {
            (0, end)
        };
        if &signature != b"vf" {
            return Err("Missing LiveMaker VF signature".into());
        }
        let version = word(&mut r)?;
        if version < 100 {
            return Err(format!("Unsupported VF archive version {version}"));
        }
        let count = word(&mut r)?;
        if count > MAX_ENTRIES {
            return Err("Too many VF entries".into());
        }
        let mut names = Vec::new();
        let mut name_key = 0;
        let mut name_bytes = 0;
        for _ in 0..count {
            let len = word(&mut r)? as usize;
            name_bytes += len.min(4097);
            if len == 0 || len > 4096 || name_bytes > MAX_NAMES {
                return Err("Invalid VF filename length".into());
            }
            let mut bytes = vec![0; len];
            read_exact(&mut r, &mut bytes)?;
            for b in &mut bytes {
                *b ^= next_key(&mut name_key) as u8;
            }
            let name = SHIFT_JIS
                .decode_without_bom_handling_and_without_replacement(&bytes)
                .or_else(|| GBK.decode_without_bom_handling_and_without_replacement(&bytes))
                .ok_or("Invalid CP932/GBK filename")?
                .into_owned();
            names.push(name);
        }
        let mut offsets = Vec::with_capacity(count as usize + 1);
        let mut offset_key = 0;
        for _ in 0..=count {
            let mask = next_key(&mut offset_key);
            let lo = word(&mut r)?;
            let high = word(&mut r)?;
            let offset = base
                .checked_add(decode_offset(version, lo, high, mask))
                .ok_or("VF member offset overflow")?;
            offsets.push(offset);
        }
        let mut methods = vec![0; count as usize];
        read_exact(&mut r, &mut methods)?;
        // Unknown attributes and per-member checksums, four bytes of each per entry.
        r.seek(SeekFrom::Current(8 * i64::from(count)))
            .map_err(|e| e.to_string())?;
        let mut flags = vec![0; count as usize];
        read_exact(&mut r, &mut flags)?;
        let directory_end = r.stream_position().map_err(|e| e.to_string())?;
        if directory_end > limit {
            return Err("Truncated VF directory".into());
        }
        let (data_start, parts, total_limit) = if let Some((data_path, data, size)) = external {
            if base != 0 {
                return Err("Unexpected EXE trailer in external VF index".into());
            }
            let mut parts = vec![ArchivePart {
                reader: BufReader::new(data),
                start: 0,
                len: size,
            }];
            let mut cursor = size;
            for extra_path in split_siblings(&data_path)? {
                let (extra_file, extra_len) = open_regular(&extra_path)?;
                if extra_len == 0 {
                    continue;
                }
                let next_cursor = cursor
                    .checked_add(extra_len)
                    .ok_or("VF split archive exceeds 64-bit size limit")?;
                parts.push(ArchivePart {
                    reader: BufReader::new(extra_file),
                    start: cursor,
                    len: extra_len,
                });
                cursor = next_cursor;
            }
            (0, parts, cursor)
        } else {
            let mut parts = vec![ArchivePart {
                reader: r,
                start: 0,
                len: limit,
            }];
            let mut cursor = limit;
            if base == 0 && ext.eq_ignore_ascii_case("dat") {
                for extra_path in split_siblings(path)? {
                    let (extra_file, extra_len) = open_regular(&extra_path)?;
                    if extra_len == 0 {
                        continue;
                    }
                    let next_cursor = cursor
                        .checked_add(extra_len)
                        .ok_or("VF split archive exceeds 64-bit size limit")?;
                    parts.push(ArchivePart {
                        reader: BufReader::new(extra_file),
                        start: cursor,
                        len: extra_len,
                    });
                    cursor = next_cursor;
                }
            }
            (directory_end, parts, cursor)
        };
        if data_start > total_limit
            || offsets.first().is_none_or(|&x| x < data_start)
            || offsets.last().is_none_or(|&x| x > total_limit)
        {
            return Err("VF data is missing, split or outside this file".into());
        }
        let mut entries = BTreeMap::new();
        for (i, name) in names.into_iter().enumerate() {
            let offset = offsets[i];
            let size = offsets[i + 1]
                .checked_sub(offset)
                .ok_or("Unordered VF member offsets")?;
            let Ok(index) = key(&name) else {
                if lenient {
                    continue;
                }
                return Err(format!("Invalid VF member name: {name:?}"));
            };
            if entries
                .insert(
                    index,
                    Entry {
                        name,
                        offset,
                        size,
                        method: methods[i],
                        flag: flags[i],
                        disk_path: None,
                    },
                )
                .is_some()
                && !lenient
            {
                return Err("Duplicate VF member name".into());
            }
        }
        Ok(Self {
            backend: ArchiveBackend::Vf(parts),
            version,
            entries,
            source: path.to_owned(),
        })
    }

    fn read_range(&mut self, mut offset: u64, mut dst: &mut [u8]) -> Result<()> {
        let ArchiveBackend::Vf(parts) = &mut self.backend else {
            return Err("VF range read called on directory project".into());
        };
        while !dst.is_empty() {
            let part_index = parts.partition_point(|part| part.start + part.len <= offset);
            let part = parts
                .get_mut(part_index)
                .ok_or("VF read extends past archive end")?;
            let local = offset - part.start;
            let available = (part.len - local) as usize;
            if available == 0 {
                return Err("VF read encountered an empty archive part".into());
            }
            let take = dst.len().min(available);
            part.reader
                .seek(SeekFrom::Start(local))
                .map_err(|e| e.to_string())?;
            read_exact(&mut part.reader, &mut dst[..take])?;
            offset += take as u64;
            dst = &mut dst[take..];
        }
        Ok(())
    }

    /// The container file this archive was opened from (a DAT or the game EXE).
    pub fn source(&self) -> &Path {
        &self.source
    }

    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.values()
    }

    /// Read an image header without loading the entire image when stored verbatim.
    pub fn prefix(&mut self, name: &str, limit: usize) -> Result<Vec<u8>> {
        let entry = self.entries.get(&key(name)?).ok_or("Missing VF member")?;
        if let Some(disk_path) = &entry.disk_path {
            let (mut file, size) = open_regular(disk_path)?;
            let mut data = vec![0; size.min(limit as u64) as usize];
            read_exact(&mut file, &mut data)?;
            return Ok(data);
        }
        if entry.method != 1 {
            let mut data = self.read(name)?;
            data.truncate(limit);
            return Ok(data);
        }
        let offset = entry.offset;
        let mut data = vec![0; entry.size.min(limit as u64) as usize];
        self.read_range(offset, &mut data)?;
        Ok(data)
    }

    pub fn read(&mut self, name: &str) -> Result<Vec<u8>> {
        let entry = self
            .entries
            .get(&key(name)?)
            .ok_or_else(|| format!("Missing VF member {name}"))?;
        if let Some(disk_path) = entry.disk_path.clone() {
            let (mut file, size) = open_regular(&disk_path)?;
            if size > MAX_ASSET {
                return Err(format!("Project file {name} exceeds the size limit"));
            }
            let mut data = vec![0; size as usize];
            read_exact(&mut file, &mut data)?;
            return Ok(data);
        }
        // Methods 0/1 are zlib/uncompressed; 2/3 are LiveMaker Pro scrambled
        // (method 3 combines scrambling with zlib). Per pylivemaker, encrypt_flag
        // only controls checksum computation and does not alter decompression.
        if entry.method > 3 {
            return Err(format!(
                "Unsupported encoding {} (flag {}) for {name}",
                entry.method, entry.flag
            ));
        }
        if entry.size > MAX_ASSET {
            return Err(format!("VF member {name} exceeds the size limit"));
        }
        let offset = entry.offset;
        let size = entry.size as usize;
        let method = entry.method;
        let flag = entry.flag;
        let mut raw = vec![0; size];
        self.read_range(offset, &mut raw)?;
        let data = match method {
            0 => decompress_to_vec_zlib_with_limit(&raw, MAX_ASSET as usize).map_err(|e| {
                format!("Invalid or oversized zlib member {name}: {}", e.status as i8)
            })?,
            1 => raw,
            2 => unscramble(&raw).map_err(|e| format!("{name}: {e}"))?,
            3 => {
                let plain = unscramble(&raw).map_err(|e| format!("{name}: {e}"))?;
                decompress_to_vec_zlib_with_limit(&plain, MAX_ASSET as usize).map_err(|e| {
                    format!("Invalid or oversized zlib member {name}: {}", e.status as i8)
                })?
            }
            _ => {
                return Err(format!(
                    "Unsupported encoding {method} (flag {flag}) for {name}"
                ))
            }
        };
        if data.len() > MAX_ASSET as usize {
            return Err(format!("VF member {name} exceeds the size limit"));
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unscrambles_livemaker_pro_chunks() {
        // Generated by the pylivemaker reference implementation for the plaintext
        // b"LiveMaker Pro scramble: 0123456789", chunk size 7, seed 0x12345678.
        let cipher = hex_bytes(
            "0700000078563412653a20303132334c6976654d616b65722050726f20736372616d626c343536373839",
        );
        assert_eq!(
            unscramble(&cipher).unwrap(),
            b"LiveMaker Pro scramble: 0123456789"
        );
        assert!(unscramble(&[0, 0, 0, 0, 0, 0, 0, 0]).is_err());
        assert_eq!(unscramble(b"short").unwrap(), b"short");
    }

    #[test]
    fn decodes_large_64bit_vf_offsets_across_versions() {
        for (version, offset, mask) in [
            (100u32, 0x0000_0001_2345_6789u64, 0x8000_0001u32),
            (101, 0x0000_0000_0000_1234, 0x8000_0001),
            (102, 0x0000_0001_2345_6789, 0x8000_0001),
            (102, 0x0000_0002_89ab_cdef, 0x7000_0001),
        ] {
            let mask64 = if version >= 101 {
                i64::from(mask as i32) as u64
            } else {
                u64::from(mask)
            };
            let encoded = offset ^ mask64;
            let lo = encoded as u32;
            let high = (encoded >> 32) as u32;
            assert_eq!(decode_offset(version, lo, high, mask), offset);
        }
    }

    fn hex_bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect()
    }
}
