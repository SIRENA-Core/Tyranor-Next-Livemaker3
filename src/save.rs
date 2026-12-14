//! Native save-slot bridge shared with the Android host.
//!
//! LiveNovel's `GameSave` (0x26), `GameLoad` (0x27) and `GetSaveCaption` (0x1B)
//! operate on the original save UI's numbered slots. The interpreter is
//! deterministic (a position is fully described by its input history), so the
//! host persists one JSON file per slot below
//! `<game folder>/livemaker-saves/native/slot-<N>.json`. The interpreter only
//! needs the caption for `GetSaveCaption`; everything else in the file belongs
//! to the host store and is ignored here.
//!
//! The original engine additionally writes `save.dat`: a VF container whose
//! `GAMESAVEDATA<n>` members hold a binary snapshot of every global variable.
//! [`SaveArchive`] reads those members in place (read-only) and decodes the
//! variable table so a host can inspect the slots or import their state.

use std::fs;
use std::path::{Path, PathBuf};

use encoding_rs::SHIFT_JIS;
use serde::Deserialize;
use serde_json::{json, Value as Json};

/// Highest slot number the bridge accepts. The game's slot menu enumerates 50
/// rows (0-49); the bound is generous enough for other LiveNovel projects while
/// keeping the file name space finite.
pub const MAX_SLOT: i32 = 999;
/// Number of slots the original save/load menus enumerate (`ListSaveCaption`).
pub const LISTED_SLOTS: i32 = 50;
/// A host slot file may hold a full VM snapshot JSON (format 2); anything
/// larger than 8 MiB cannot be a slot this runtime wrote.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Captions are short menu labels; an oversized value is treated as corrupt.
const MAX_CAPTION_CHARS: usize = 4096;

/// Prefix of the members that hold one native save slot inside `save.dat`.
pub const SAVE_ENTRY_PREFIX: &str = "GAMESAVEDATA";
/// Highest native slot number accepted from a `save.dat` member name.
pub const MAX_NATIVE_SLOT: i32 = 9999;
/// A `GAMESAVEDATA` member is a snapshot of the whole project state; anything
/// much larger than the observed ~200 KiB is treated as corrupt.
const MAX_SAVE_MEMBER_BYTES: usize = 16 * 1024 * 1024;
/// The slot menu lists dozens of variables; the cap keeps a malformed member
/// from demanding unbounded memory.
const MAX_SAVE_VARIABLES: usize = 16_384;
/// Variable names are short CP932 identifiers; longer strings cannot be names.
const MAX_VARIABLE_NAME_BYTES: usize = 200;
/// LiveMaker arrays support up to three dimensions (observed maximum is two).
const MAX_ARRAY_RANK: u32 = 3;
/// Element budget of one array; matches the interpreter's own allocation cap.
const MAX_ARRAY_ELEMENTS: usize = 1_048_576;
/// Observed `GAMESAVEDATA` snapshot format versions (200 in older LiveMaker 3,
/// 202 in newer releases such as LiveMaker Pro 3).
const MIN_SAVE_HEADER_VERSION: u32 = 200;
const MAX_SAVE_HEADER_VERSION: u32 = 202;
/// Maximum line/label number accepted when decoding execution frames.
const MAX_FRAME_LINE: u32 = 1_000_000;
/// x87 80-bit extended-precision floats occupy ten bytes each.
const EXTENDED_BYTES: usize = 10;

#[derive(Deserialize)]
struct NativeSlot {
    /// Host stores may grow extra fields; only the caption is read here.
    #[serde(default)]
    caption: Option<String>,
}

/// One typed value from a native save variable table.
#[derive(Clone, Debug, PartialEq)]
pub enum SaveValue {
    Int(i32),
    Float(f64),
    Flag(bool),
    Str(String),
}

impl SaveValue {
    /// JSON rendering: flags stay booleans so callers can tell them from ints.
    pub fn to_json(&self) -> Json {
        match self {
            Self::Int(value) => json!(value),
            Self::Float(value) => json!(value),
            Self::Flag(value) => json!(value),
            Self::Str(value) => json!(value),
        }
    }
}

/// One variable restored from a `GAMESAVEDATA` snapshot.
#[derive(Clone, Debug)]
pub struct SaveVariable {
    /// CP932 variable name (the engine's variable identifier).
    pub name: String,
    /// Element kind: 1 = int, 2 = float, 3 = flag, 4 = string.
    pub kind: u8,
    /// 0 for scalars, 1..=3 for arrays.
    pub rank: u32,
    /// Declared dimension sizes for arrays (empty for scalars).
    pub dims: Vec<u32>,
    /// Number of stored values (`dims` multiplied out for arrays).
    pub count: u32,
    /// Values in row-major order.
    pub values: Vec<SaveValue>,
}

impl SaveVariable {
    /// True for a scalar (rank-0) variable.
    pub fn is_scalar(&self) -> bool {
        self.rank == 0
    }
}

/// One execution frame `(script.lsb, line/label)` decoded from the context block
/// immediately preceding the variable table in a `GAMESAVEDATA` snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveFrame {
    pub script: String,
    pub line: u32,
}

/// One decoded native save slot.
#[derive(Clone, Debug)]
pub struct SaveSlot {
    pub version: u32,
    pub slot: i32,
    pub caption: String,
    /// Script recorded in the snapshot header (`Page` passed to `GameSave`).
    pub script: String,
    /// Label/line recorded in the snapshot header (`Label` passed to `GameSave`).
    pub label: u32,
    /// Execution frames and call stack recorded immediately before the variable
    /// table (active frame first, followed by saved/caller frames).
    pub frames: Vec<SaveFrame>,
    /// File offset of the decoded variable table inside the member.
    pub table_offset: usize,
    /// Global variable table, in snapshot order.
    pub variables: Vec<SaveVariable>,
}

impl SaveSlot {
    /// Picks the best resume target `script.lsb:LINE` present in the game
    /// archive without hardcoding game-specific chart names.
    pub fn recommended_target(&self, has_script: impl Fn(&str) -> bool) -> Option<String> {
        if !self.script.is_empty()
            && !is_save_menu_script(&self.script)
            && has_script(&self.script)
        {
            return Some(format!("{}:{}", self.script, self.label));
        }
        if let Some(frame) = self
            .frames
            .iter()
            .find(|frame| !is_save_menu_script(&frame.script) && has_script(&frame.script))
        {
            return Some(format!("{}:{}", frame.script, frame.line));
        }
        if let Some(frame) = self.frames.iter().find(|frame| has_script(&frame.script)) {
            return Some(format!("{}:{}", frame.script, frame.line));
        }
        if !self.script.is_empty() && has_script(&self.script) {
            return Some(format!("{}:{}", self.script, self.label));
        }
        None
    }

    /// JSON description of the slot, including every decoded variable.
    pub fn to_json(&self) -> Json {
        let frames: Vec<Json> = self
            .frames
            .iter()
            .map(|frame| {
                json!({
                    "script": frame.script,
                    "line": frame.line,
                })
            })
            .collect();
        let variables: Vec<Json> = self
            .variables
            .iter()
            .map(|variable| {
                json!({
                    "name": variable.name,
                    "kind": variable.kind,
                    "rank": variable.rank,
                    "dims": variable.dims,
                    "count": variable.count,
                    "values": variable.values.iter().map(SaveValue::to_json).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({
            "version": self.version,
            "slot": self.slot,
            "caption": self.caption,
            "script": self.script,
            "label": self.label,
            "frames": frames,
            "variable_table_offset": self.table_offset,
            "variables": variables,
        })
    }

    /// Value of a scalar string variable, or `None` when absent/not a string.
    pub fn string(&self, name: &str) -> Option<&str> {
        let variable = self.variables.iter().find(|item| item.name == name)?;
        match variable.values.first() {
            Some(SaveValue::Str(value)) => Some(value),
            _ => None,
        }
    }

    /// Value of a scalar integer/flag variable, or `None` when absent.
    pub fn integer(&self, name: &str) -> Option<i32> {
        let variable = self.variables.iter().find(|item| item.name == name)?;
        if !variable.is_scalar() {
            return None;
        }
        match variable.values.first() {
            Some(SaveValue::Int(value)) => Some(*value),
            Some(SaveValue::Flag(value)) => Some(i32::from(*value)),
            _ => None,
        }
    }
}

/// Read-only access to a native `save.dat` container.
pub struct SaveArchive {
    archive: crate::archive::Archive,
}

impl SaveArchive {
    /// Opens a `save.dat` (or an EXE/appended container holding one).
    pub fn open(path: &Path) -> crate::archive::Result<Self> {
        Ok(Self {
            archive: crate::archive::Archive::open_lenient(path)?,
        })
    }

    /// Slot numbers present in the container, ascending.
    pub fn slot_numbers(&mut self) -> Vec<i32> {
        let mut slots: Vec<i32> = self
            .archive
            .entries()
            .filter_map(|entry| native_slot_index(&entry.name))
            .collect();
        slots.sort_unstable();
        slots.dedup();
        slots
    }

    /// Captions of every slot the container stores (unreadable slots are empty).
    pub fn captions(&mut self) -> Vec<(i32, String)> {
        self.slot_numbers()
            .into_iter()
            .map(|slot| {
                let caption = match self.read_member(slot) {
                    Ok(bytes) => parse_header(&bytes)
                        .map(|header| header.caption)
                        .unwrap_or_default(),
                    Err(_) => String::new(),
                };
                (slot, caption)
            })
            .collect()
    }

    /// Reads and decodes one slot.
    pub fn read_slot(&mut self, slot: i32) -> crate::archive::Result<SaveSlot> {
        let bytes = self.read_member(slot)?;
        let header = parse_header(&bytes)?;
        let (table_offset, variables) = parse_variable_table(&bytes)?;
        let frames = parse_execution_frames(&bytes, header.end, table_offset);
        Ok(SaveSlot {
            version: header.version,
            slot,
            caption: header.caption,
            script: header.script,
            label: header.label,
            frames,
            table_offset,
            variables,
        })
    }

    fn read_member(&mut self, slot: i32) -> crate::archive::Result<Vec<u8>> {
        if !(0..=MAX_NATIVE_SLOT).contains(&slot) {
            return Err(format!("Native save slot {slot} is out of range"));
        }
        let name = format!("{SAVE_ENTRY_PREFIX}{slot}");
        let bytes = self
            .archive
            .read(&name)
            .map_err(|error| format!("Native save slot {slot}: {error}"))?;
        if bytes.len() > MAX_SAVE_MEMBER_BYTES {
            return Err(format!("Native save slot {slot} is too large"));
        }
        Ok(bytes)
    }
}

/// `Some(n)` when `name` is exactly `GAMESAVEDATA<n>` (ASCII case-insensitive).
fn native_slot_index(name: &str) -> Option<i32> {
    let upper = name.to_ascii_uppercase();
    let rest = upper.strip_prefix(SAVE_ENTRY_PREFIX)?;
    if rest.is_empty() || !rest.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    rest.parse()
        .ok()
        .filter(|slot| (0..=MAX_NATIVE_SLOT).contains(slot))
}

struct SaveHeader {
    version: u32,
    caption: String,
    script: String,
    label: u32,
    end: usize,
}

/// Decodes the fixed header: format version, caption, recorded script and label.
fn parse_header(bytes: &[u8]) -> crate::archive::Result<SaveHeader> {
    let mut reader = Cursor::new(bytes);
    let version = reader.u32()?;
    if !(MIN_SAVE_HEADER_VERSION..=MAX_SAVE_HEADER_VERSION).contains(&version) {
        return Err(format!(
            "Unsupported native save version {version} (expected {MIN_SAVE_HEADER_VERSION}..={MAX_SAVE_HEADER_VERSION})"
        ));
    }
    let caption = reader.string(MAX_CAPTION_CHARS)?;
    let script = reader.string(MAX_CAPTION_CHARS)?;
    let label = if reader.offset + 4 <= bytes.len() {
        reader.u32()?
    } else {
        0
    };
    Ok(SaveHeader {
        version,
        caption,
        script,
        label,
        end: reader.offset,
    })
}

/// True when `script` is an in-game save/load menu chart rather than a gameplay
/// chart that should be resumed directly.
fn is_save_menu_script(script: &str) -> bool {
    let normalized = script.replace('\\', "/").to_ascii_lowercase();
    let file = normalized.rsplit('/').next().unwrap_or(&normalized);
    matches!(
        file,
        "セーブ.lsb" | "ロード.lsb" | "save.lsb" | "load.lsb" | "クイックセーブ.lsb" | "クイックロード.lsb"
    )
}

/// Locates and decodes the global variable table, returning its byte offset.
///
/// Real LiveMaker 3 `GAMESAVEDATA` members store `[u32 var_count]` followed by
/// `var_count` records of `[u8 kind][name][rank][dims][count][values][7-byte trailer]`.
/// When that exact counted layout is not present (e.g. legacy synthetic fixtures
/// without a leading count/kind byte), falls back to the legacy record scanner.
fn parse_variable_table(bytes: &[u8]) -> crate::archive::Result<(usize, Vec<SaveVariable>)> {
    let header_end = header_end(bytes)?;
    let mut best_counted: Option<(usize, Vec<SaveVariable>)> = None;
    let mut start = header_end;
    while start + 12 < bytes.len() {
        if let Some((variables, _end)) = parse_counted_table(bytes, start) {
            if best_counted
                .as_ref()
                .is_none_or(|(_, existing)| variables.len() > existing.len())
            {
                best_counted = Some((start, variables));
            }
        }
        start += 1;
    }
    if let Some(found) = best_counted {
        return Ok(found);
    }

    let mut best: Option<(usize, Vec<SaveVariable>)> = None;
    let mut start = header_end;
    while start + 8 < bytes.len() {
        if let Some((variables, _end)) = parse_chain(bytes, start) {
            if best
                .as_ref()
                .is_none_or(|(_, existing)| variables.len() > existing.len())
            {
                best = Some((start, variables));
            }
        }
        start += 1;
    }
    best.ok_or_else(|| "Native save variable table was not found".to_owned())
}

/// Byte offset just past the caption/script header.
fn header_end(bytes: &[u8]) -> crate::archive::Result<usize> {
    let mut reader = Cursor::new(bytes);
    let version = reader.u32()?;
    if !(MIN_SAVE_HEADER_VERSION..=MAX_SAVE_HEADER_VERSION).contains(&version) {
        return Err(format!(
            "Unsupported native save version {version} (expected {MIN_SAVE_HEADER_VERSION}..={MAX_SAVE_HEADER_VERSION})"
        ));
    }
    reader.string(MAX_CAPTION_CHARS)?;
    reader.string(MAX_CAPTION_CHARS)?;
    Ok(reader.offset)
}

/// Parses `[u32 count]` followed by `count` typed variable records, each
/// prefixed by its own `u8 kind` (1..=4) and ended by the 7-byte trailer
/// `[0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x00]`.
fn parse_counted_table(bytes: &[u8], start: usize) -> Option<(Vec<SaveVariable>, usize)> {
    let total = read_u32(bytes, start)? as usize;
    if total == 0 || total > MAX_SAVE_VARIABLES {
        return None;
    }
    let mut offset = start.checked_add(4)?;
    let mut variables = Vec::with_capacity(total.min(512));
    for _ in 0..total {
        let (variable, next) = parse_typed_variable(bytes, offset)?;
        variables.push(variable);
        offset = next;
    }
    Some((variables, offset))
}

/// Parses one leading-kind variable record (`[u8 kind][name][rank][dims][count][values][7-byte trailer]`).
fn parse_typed_variable(bytes: &[u8], start: usize) -> Option<(SaveVariable, usize)> {
    let kind = *bytes.get(start)?;
    let encoding = Encoding::from_kind(kind)?;
    let mut offset = start.checked_add(1)?;
    let name_len = read_u32(bytes, offset)? as usize;
    if name_len == 0 || name_len > MAX_VARIABLE_NAME_BYTES {
        return None;
    }
    let name_start = offset.checked_add(4)?;
    let name_end = name_start.checked_add(name_len)?;
    let name_bytes = bytes.get(name_start..name_end)?;
    if !valid_cp932_name(name_bytes) {
        return None;
    }
    let name = SHIFT_JIS
        .decode_without_bom_handling_and_without_replacement(name_bytes)?
        .into_owned();
    offset = name_end;
    let rank = read_u32(bytes, offset)?;
    if rank > MAX_ARRAY_RANK {
        return None;
    }
    offset += 4;
    let mut dims = Vec::with_capacity(rank as usize);
    for _ in 0..rank {
        let dim = read_u32(bytes, offset)? as usize;
        if dim == 0 || dim > MAX_ARRAY_ELEMENTS {
            return None;
        }
        dims.push(dim as u32);
        offset += 4;
    }
    let count = read_u32(bytes, offset)? as usize;
    if count > MAX_ARRAY_ELEMENTS {
        return None;
    }
    offset += 4;
    if rank > 0 {
        let expected: usize = dims.iter().map(|&dim| dim as usize).product();
        if expected != count {
            return None;
        }
    }
    let (values, trailer) = encoding.decode(bytes, offset, count)?;
    if bytes.get(trailer..trailer + 7)? != [0, 0, 0xff, 0xff, 0xff, 0xff, 0] {
        return None;
    }
    Some((
        SaveVariable {
            name,
            kind,
            rank,
            dims,
            count: count as u32,
            values,
        },
        trailer + 7,
    ))
}

/// Extracts `(script.lsb, line)` execution frames & call-stack entries from the
/// context block immediately preceding the variable table.
///
/// Scene objects stored earlier in the snapshot also reference `.lsc` callbacks
/// and `.gal` artwork; only `.lsb` pairs located *after* the last `.lsc`/`.gal`
/// component string belong to the execution context / call stack tail.
fn parse_execution_frames(bytes: &[u8], header_end: usize, table_offset: usize) -> Vec<SaveFrame> {
    if table_offset <= header_end || table_offset > bytes.len() {
        return Vec::new();
    }
    let region = &bytes[header_end..table_offset];
    // Find the end of the last component asset/callback string (`.lsc` or `.gal`)
    // so component-embedded `.lsb` properties are excluded.
    let mut scan_from = 0usize;
    let mut i = 0usize;
    while i + 8 <= region.len() {
        if let Some((text, end)) = read_cp932_path_string(region, i) {
            let lower = text.to_ascii_lowercase();
            if lower.ends_with(".lsc") || lower.ends_with(".gal") || lower.ends_with(".lcm") {
                scan_from = end;
                i = end;
                continue;
            }
        }
        i += 1;
    }

    let mut frames = Vec::new();
    let mut offset = scan_from;
    while offset + 9 <= region.len() {
        if let Some((script, end)) = read_cp932_path_string(region, offset) {
            if script.len() > 4 && script.to_ascii_lowercase().ends_with(".lsb") {
                if let Some(line) = read_u32(region, end).filter(|&line| line <= MAX_FRAME_LINE) {
                    let frame = SaveFrame { script, line };
                    if !frames.contains(&frame) {
                        frames.push(frame);
                    }
                    offset = end + 4;
                    continue;
                }
            }
        }
        offset += 1;
    }
    frames
}

fn read_cp932_path_string(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    let len = read_u32(bytes, start)? as usize;
    if !(5..=MAX_VARIABLE_NAME_BYTES).contains(&len) {
        return None;
    }
    let end = start.checked_add(4)?.checked_add(len)?;
    let raw = bytes.get(start + 4..end)?;
    if !valid_cp932_name(raw) {
        return None;
    }
    let text = SHIFT_JIS
        .decode_without_bom_handling_and_without_replacement(raw)?
        .into_owned();
    Some((text, end))
}

/// Parses consecutive variable records starting at `start`.
fn parse_chain(bytes: &[u8], start: usize) -> Option<(Vec<SaveVariable>, usize)> {
    let mut offset = start;
    let mut variables = Vec::new();
    loop {
        if variables.len() >= MAX_SAVE_VARIABLES {
            break;
        }
        let Some((variable, next)) = parse_variable(bytes, offset) else {
            break;
        };
        variables.push(variable);
        offset = next;
    }
    (!variables.is_empty()).then_some((variables, offset))
}

/// Parses one variable record, or returns `None` when the bytes do not match.
fn parse_variable(bytes: &[u8], start: usize) -> Option<(SaveVariable, usize)> {
    let name_len = read_u32(bytes, start)? as usize;
    if name_len == 0 || name_len > MAX_VARIABLE_NAME_BYTES {
        return None;
    }
    let name_start = start.checked_add(4)?;
    let name_end = name_start.checked_add(name_len)?;
    let name_bytes = bytes.get(name_start..name_end)?;
    if !valid_cp932_name(name_bytes) {
        return None;
    }
    let name = SHIFT_JIS
        .decode_without_bom_handling_and_without_replacement(name_bytes)?
        .into_owned();
    let mut offset = name_end;
    let rank = read_u32(bytes, offset)?;
    if rank > MAX_ARRAY_RANK {
        return None;
    }
    offset += 4;
    let mut dims = Vec::with_capacity(rank as usize);
    for _ in 0..rank {
        let dim = read_u32(bytes, offset)? as usize;
        if dim == 0 || dim > MAX_ARRAY_ELEMENTS {
            return None;
        }
        dims.push(dim as u32);
        offset += 4;
    }
    let count = read_u32(bytes, offset)? as usize;
    if count > MAX_ARRAY_ELEMENTS {
        return None;
    }
    offset += 4;
    if rank > 0 {
        let expected: usize = dims.iter().map(|&dim| dim as usize).product();
        if expected != count {
            return None;
        }
    }
    let mut fits = Vec::new();
    for encoding in [
        Encoding::Int,
        Encoding::Flag,
        Encoding::Float,
        Encoding::Str,
    ] {
        if let Some((values, trailer)) = encoding.decode(bytes, offset, count) {
            if let Some(kind) = trailer_kind(bytes, trailer) {
                fits.push((encoding, values, trailer, kind));
            }
        }
    }
    // Prefer the encoding that agrees with the record trailer's type byte; the
    // trailer disambiguates an empty string (four-byte zero length) from int 0.
    // Arrays whose elements contain text are sometimes tagged with a numeric
    // kind byte (the game stores string arrays as kind 2). Prefer a successful
    // string decode when it yields non-empty text; fixed-size numeric layouts
    // cannot contain CP932 text and therefore stay on the numeric branch.
    let textual = fits.iter().find(|(encoding, values, _, _)| {
        *encoding == Encoding::Str
            && values
                .iter()
                .any(|value| matches!(value, SaveValue::Str(text) if !text.is_empty()))
    });
    let chosen = textual
        .or_else(|| {
            fits.iter()
                .find(|(encoding, .., kind)| encoding.kind() == *kind)
        })
        .or_else(|| fits.first())?;
    let (encoding, values, trailer, _kind) = chosen;
    Some((
        SaveVariable {
            name,
            kind: encoding.kind(),
            rank,
            dims,
            count: count as u32,
            values: values.clone(),
        },
        trailer + 8,
    ))
}

/// True when `raw` is a plausible CP932 variable name: printable ASCII and
/// well-formed double-byte pairs only. Lone half-width kana bytes are rejected
/// because they never occur in identifiers and otherwise create false matches
/// while scanning.
fn valid_cp932_name(raw: &[u8]) -> bool {
    let mut index = 0;
    while index < raw.len() {
        let byte = raw[index];
        if (0x20..0x7f).contains(&byte) {
            index += 1;
            continue;
        }
        if (0x81..=0x9f).contains(&byte) || (0xe0..=0xfc).contains(&byte) {
            let Some(&trail) = raw.get(index + 1) else {
                return false;
            };
            if !((0x40..=0x7e).contains(&trail) || (0x80..=0xfc).contains(&trail)) {
                return false;
            }
            index += 2;
            continue;
        }
        return false;
    }
    true
}

/// Value encodings observed in `GAMESAVEDATA` variable records.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Encoding {
    Int,
    Flag,
    Float,
    Str,
}

impl Encoding {
    fn from_kind(kind: u8) -> Option<Self> {
        match kind {
            1 => Some(Self::Int),
            2 => Some(Self::Float),
            3 => Some(Self::Flag),
            4 => Some(Self::Str),
            _ => None,
        }
    }

    fn kind(self) -> u8 {
        match self {
            Self::Int => 1,
            Self::Flag => 3,
            Self::Float => 2,
            Self::Str => 4,
        }
    }

    /// Decodes `count` elements; returns the values and the trailer offset.
    fn decode(self, bytes: &[u8], start: usize, count: usize) -> Option<(Vec<SaveValue>, usize)> {
        let mut offset = start;
        let mut values = Vec::with_capacity(count.min(4096));
        for _ in 0..count {
            let value = match self {
                Self::Int => {
                    let raw = bytes.get(offset..offset + 4)?;
                    offset += 4;
                    SaveValue::Int(i32::from_le_bytes(raw.try_into().ok()?))
                }
                Self::Flag => {
                    let raw = *bytes.get(offset)?;
                    offset += 1;
                    SaveValue::Flag(raw != 0)
                }
                Self::Float => {
                    let raw = bytes.get(offset..offset + EXTENDED_BYTES)?;
                    offset += EXTENDED_BYTES;
                    SaveValue::Float(extended80(raw)?)
                }
                Self::Str => {
                    let length = read_u32(bytes, offset)? as usize;
                    offset += 4;
                    if length > MAX_ARRAY_ELEMENTS {
                        return None;
                    }
                    let raw = bytes.get(offset..offset + length)?;
                    offset += length;
                    SaveValue::Str(
                        SHIFT_JIS
                            .decode_without_bom_handling_and_without_replacement(raw)?
                            .into_owned(),
                    )
                }
            };
            values.push(value);
        }
        Some((values, offset))
    }
}

/// Checks the 8-byte record trailer at `offset`:
/// `u16 0, u32 0xffffffff, u8 0, u8 kind`. Returns `kind` when it matches.
fn trailer_kind(bytes: &[u8], offset: usize) -> Option<u8> {
    let trailer = bytes.get(offset..offset + 8)?;
    if trailer[..2] != [0, 0] || trailer[2..6] != [0xff, 0xff, 0xff, 0xff] {
        return None;
    }
    let kind = trailer[7];
    (trailer[6] == 0 && (1..=4).contains(&kind)).then_some(kind)
}

/// Decodes an x87 80-bit extended-precision float (Turbo Pascal `Extended`).
fn extended80(raw: &[u8]) -> Option<f64> {
    if raw.len() != EXTENDED_BYTES {
        return None;
    }
    let mantissa = u64::from_le_bytes(raw[..8].try_into().ok()?);
    let exponent_bits = u16::from_le_bytes(raw[8..10].try_into().ok()?);
    let negative = exponent_bits & 0x8000 != 0;
    let exponent = i32::from(exponent_bits & 0x7fff);
    if exponent == 0 && mantissa == 0 {
        return Some(0.0);
    }
    if exponent == 0x7fff {
        // Infinity / NaN: keep infinity, clamp NaN to zero so imported state
        // stays replay-safe.
        let value = if mantissa == 0x8000_0000_0000_0000 {
            f64::INFINITY
        } else {
            0.0
        };
        return Some(if negative { -value } else { value });
    }
    let value = (mantissa as f64) * 2f64.powi(exponent - 16383 - 63);
    Some(if negative { -value } else { value })
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

/// Path of slot `slot` below a host-managed save root (`<save_root>/native/slot-<N>.json`),
/// or `None` for an invalid number.
pub fn slot_path_in_save_root(save_root: &Path, slot: i32) -> Option<PathBuf> {
    if !(0..=MAX_SLOT).contains(&slot) {
        return None;
    }
    Some(save_root.join("native").join(format!("slot-{slot}.json")))
}

/// Path of slot `slot` below the game folder, or `None` for an invalid number.
pub fn slot_path(folder: &Path, slot: i32) -> Option<PathBuf> {
    slot_path_in_save_root(&folder.join("livemaker-saves"), slot)
}

/// Caption stored for `slot` below `save_root`, or `""` when missing or unreadable.
pub fn read_caption_from_save_root(save_root: Option<&Path>, slot: i32) -> String {
    let Some(save_root) = save_root else {
        return String::new();
    };
    let Some(path) = slot_path_in_save_root(save_root, slot) else {
        return String::new();
    };
    let Ok(bytes) = fs::read(&path) else {
        return String::new();
    };
    if bytes.is_empty() || bytes.len() as u64 > MAX_FILE_BYTES {
        return String::new();
    }
    parse_caption(&bytes)
}

/// Caption stored for `slot`, or `""` when the slot is missing or unreadable.
///
/// An empty caption is how the original save UI represents an unused slot: the
/// load script exits when `GetSaveCaption(slot) == ""`.
pub fn read_caption(folder: Option<&Path>, slot: i32) -> String {
    let save_root = folder.map(|dir| dir.join("livemaker-saves"));
    read_caption_from_save_root(save_root.as_deref(), slot)
}

fn parse_caption(bytes: &[u8]) -> String {
    let Ok(slot) = serde_json::from_slice::<NativeSlot>(bytes) else {
        return String::new();
    };
    slot.caption
        .filter(|caption| caption.chars().count() <= MAX_CAPTION_CHARS)
        .unwrap_or_default()
}

/// Byte cursor over one `GAMESAVEDATA` member.
struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn u32(&mut self) -> crate::archive::Result<u32> {
        let raw = self
            .bytes
            .get(self.offset..self.offset + 4)
            .ok_or("Truncated native save header")?;
        self.offset += 4;
        Ok(u32::from_le_bytes(raw.try_into().unwrap()))
    }

    /// Reads a `u32` byte length followed by CP932 text.
    fn string(&mut self, max_chars: usize) -> crate::archive::Result<String> {
        let length = self.u32()? as usize;
        if length > MAX_SAVE_MEMBER_BYTES || length > max_chars.saturating_mul(8) {
            return Err("Native save header string is too long".into());
        }
        let raw = self
            .bytes
            .get(self.offset..self.offset + length)
            .ok_or("Truncated native save header string")?;
        self.offset += length;
        let text = SHIFT_JIS
            .decode_without_bom_handling_and_without_replacement(raw)
            .ok_or("Invalid CP932 in native save header")?;
        if text.chars().count() > max_chars {
            return Err("Native save header string is too long".into());
        }
        Ok(text.into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temporary_folder(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "livemaker-native-slot-{label}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(folder.join("livemaker-saves/native")).unwrap();
        folder
    }

    fn write_slot(folder: &Path, slot: i32, contents: &str) {
        fs::write(slot_path(folder, slot).unwrap(), contents).unwrap();
    }

    #[test]
    fn reads_the_stored_caption_and_ignores_unknown_fields() {
        let folder = temporary_folder("caption");
        write_slot(
            &folder,
            3,
            r#"{"version":1,"slot":3,"caption":"4. 12/24 13:45 Save","archive":"aa","scene":"bb","inputs":[],"timed_index":0}"#,
        );
        assert_eq!(read_caption(Some(folder.as_path()), 3), "4. 12/24 13:45 Save");
        // A different slot has no file.
        assert_eq!(read_caption(Some(folder.as_path()), 2), "");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn missing_malformed_and_oversized_slots_degrade_to_an_empty_caption() {
        let folder = temporary_folder("invalid");
        assert_eq!(read_caption(None, 0), "");
        assert_eq!(read_caption(Some(folder.as_path()), -1), "");
        assert_eq!(read_caption(Some(folder.as_path()), MAX_SLOT + 1), "");
        assert_eq!(read_caption(Some(folder.as_path()), 0), "");

        write_slot(&folder, 1, "not json");
        assert_eq!(read_caption(Some(folder.as_path()), 1), "");
        write_slot(&folder, 2, r#"{"caption":null}"#);
        assert_eq!(read_caption(Some(folder.as_path()), 2), "");
        write_slot(&folder, 4, " ".repeat(MAX_FILE_BYTES as usize + 1).as_str());
        assert_eq!(read_caption(Some(folder.as_path()), 4), "");

        // Slots are regular files: a directory with the slot name is ignored.
        fs::create_dir_all(slot_path(&folder, 5).unwrap()).unwrap();
        assert_eq!(read_caption(Some(folder.as_path()), 5), "");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn slot_paths_stay_inside_the_native_directory() {
        let folder = Path::new("/games/example");
        assert_eq!(
            slot_path(folder, 0).unwrap(),
            folder.join("livemaker-saves/native/slot-0.json")
        );
        assert_eq!(
            slot_path(folder, 49).unwrap(),
            folder.join("livemaker-saves/native/slot-49.json")
        );
        assert!(slot_path(folder, -1).is_none());
        assert!(slot_path(folder, MAX_SLOT + 1).is_none());
    }

    // ---- native save.dat decoding -----------------------------------------

    fn push_cp932_string(bytes: &mut Vec<u8>, text: &str) {
        let (raw, _, _) = SHIFT_JIS.encode(text);
        bytes.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&raw);
    }

    /// Builds one `GAMESAVEDATA` member from a caption/script and raw records.
    fn synthetic_member(caption: &str, script: &str, records: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&MIN_SAVE_HEADER_VERSION.to_le_bytes());
        push_cp932_string(&mut bytes, caption);
        push_cp932_string(&mut bytes, script);
        // Padding between the header and the table must not confuse the scan.
        bytes.extend_from_slice(&[0u8; 11]);
        for record in records {
            bytes.extend_from_slice(record);
        }
        bytes
    }

    fn record(name: &str, rank: u32, dims: &[u32], kind: u8, values: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = Vec::new();
        push_cp932_string(&mut bytes, name);
        bytes.extend_from_slice(&rank.to_le_bytes());
        for &dim in dims {
            bytes.extend_from_slice(&dim.to_le_bytes());
        }
        bytes.extend_from_slice(&(values.len() as u32).to_le_bytes());
        for value in values {
            bytes.extend_from_slice(value);
        }
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        bytes.push(0);
        bytes.push(kind);
        bytes
    }

    fn int_value(value: i32) -> Vec<u8> {
        value.to_le_bytes().to_vec()
    }

    fn extended80_value(value: f64) -> Vec<u8> {
        // Encode a finite f64 as the x87 80-bit extended form the engine wrote:
        // a 64-bit mantissa with the explicit integer bit and a biased exponent.
        if value == 0.0 {
            return vec![0u8; EXTENDED_BYTES];
        }
        let negative = value.is_sign_negative();
        let mut magnitude = value.abs();
        let mut exponent = 0i32;
        while magnitude >= 2.0 {
            magnitude *= 0.5;
            exponent += 1;
        }
        while magnitude < 1.0 {
            magnitude *= 2.0;
            exponent -= 1;
        }
        let mantissa = (magnitude * 2f64.powi(63)) as u64;
        let mut raw = mantissa.to_le_bytes().to_vec();
        let biased = (exponent + 16383) as u16;
        raw.extend_from_slice(&(biased | if negative { 0x8000 } else { 0 }).to_le_bytes());
        raw
    }

    fn string_value(text: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        push_cp932_string(&mut bytes, text);
        bytes
    }

    #[test]
    fn decodes_scalars_arrays_and_mixed_kinds() {
        let member = synthetic_member(
            "49. 17/06/11 11:33  LV11 艾斯",
            "ノベルシステム\\システムメニュー\\セーブ.lsb",
            &[
                record("LV", 0, &[], 1, &[int_value(11)]),
                record("HP", 0, &[], 1, &[int_value(23)]),
                record("実数A", 0, &[], 2, &[extended80_value(20.0)]),
                record("既読", 0, &[], 3, &[vec![1]]),
                record("主人公名前", 0, &[], 4, &[string_value("菲娜")]),
                record(
                    "迷宮AQ",
                    2,
                    &[3, 2],
                    1,
                    &[
                        int_value(1),
                        int_value(0),
                        int_value(2),
                        int_value(4),
                        int_value(0),
                        int_value(7),
                    ],
                ),
                record("フラグ列", 1, &[3], 3, &[vec![1], vec![0], vec![1]]),
                record(
                    "名前列",
                    1,
                    &[2],
                    4,
                    &[string_value("あ"), string_value("い")],
                ),
            ],
        );
        let header = parse_header(&member).unwrap();
        assert_eq!(header.caption, "49. 17/06/11 11:33  LV11 艾斯");
        assert_eq!(header.script, "ノベルシステム\\システムメニュー\\セーブ.lsb");
        let (offset, variables) = parse_variable_table(&member).unwrap();
        assert!(offset > header.script.len());
        let slot = SaveSlot {
            version: header.version,
            slot: 7,
            caption: header.caption,
            script: header.script,
            label: header.label,
            frames: Vec::new(),
            table_offset: offset,
            variables,
        };
        assert_eq!(slot.variables.len(), 8);
        assert_eq!(slot.integer("LV"), Some(11));
        assert_eq!(slot.integer("HP"), Some(23));
        let float = &slot.variables[2];
        assert_eq!(float.kind, 2);
        assert_eq!(float.values, vec![SaveValue::Float(20.0)]);
        assert_eq!(slot.variables[3].values, vec![SaveValue::Flag(true)]);
        assert_eq!(slot.string("主人公名前"), Some("菲娜"));
        let array = &slot.variables[5];
        assert_eq!(array.rank, 2);
        assert_eq!(array.dims, vec![3, 2]);
        assert_eq!(array.count, 6);
        assert_eq!(array.values[5], SaveValue::Int(7));
        assert_eq!(
            slot.variables[6].values,
            vec![
                SaveValue::Flag(true),
                SaveValue::Flag(false),
                SaveValue::Flag(true)
            ]
        );
        assert_eq!(
            slot.variables[7].values,
            vec![SaveValue::Str("あ".into()), SaveValue::Str("い".into())]
        );
        // Every value is exported to JSON.
        let json = slot.to_json();
        assert_eq!(json["slot"], 7);
        assert_eq!(json["variables"][0]["values"][0], 11);
        assert_eq!(json["variables"][4]["values"][0], "菲娜");
    }

    #[test]
    fn empty_strings_are_not_mistaken_for_int_zero() {
        let member = synthetic_member(
            "caption",
            "script.lsb",
            &[
                record("文字列A", 0, &[], 4, &[string_value("")]),
                record("整数A", 0, &[], 1, &[int_value(0)]),
            ],
        );
        let (_, variables) = parse_variable_table(&member).unwrap();
        assert_eq!(variables.len(), 2);
        assert_eq!(variables[0].kind, 4);
        assert_eq!(variables[0].values, vec![SaveValue::Str(String::new())]);
        assert_eq!(variables[1].kind, 1);
        assert_eq!(variables[1].values, vec![SaveValue::Int(0)]);
    }

    #[test]
    fn malformed_members_are_rejected_without_panicking() {
        assert!(parse_header(&[]).is_err());
        assert!(parse_header(&MIN_SAVE_HEADER_VERSION.to_le_bytes()).is_err());
        let mut bad_version = MIN_SAVE_HEADER_VERSION.to_le_bytes().to_vec();
        bad_version[0] = 7;
        assert!(parse_header(&bad_version).is_err());

        // A member with a valid header but no table fails cleanly.
        let empty = synthetic_member("caption", "script", &[]);
        assert!(parse_variable_table(&empty).is_err());

        // Truncated members never panic.
        let full = synthetic_member(
            "caption",
            "script",
            &[record("LV", 0, &[], 1, &[int_value(11)])],
        );
        for length in 0..full.len() {
            let _ = parse_header(&full[..length]);
            let _ = parse_variable_table(&full[..length]);
        }

        // A dimension product that disagrees with the element count is rejected.
        let mut wrong = Vec::new();
        push_cp932_string(&mut wrong, "bad");
        wrong.extend_from_slice(&2u32.to_le_bytes());
        wrong.extend_from_slice(&3u32.to_le_bytes());
        wrong.extend_from_slice(&4u32.to_le_bytes());
        wrong.extend_from_slice(&2u32.to_le_bytes()); // 3*4 != 2
        assert!(parse_variable(&wrong, 0).is_none());
    }

    #[test]
    fn extended80_matches_reference_values() {
        assert_eq!(extended80(&extended80_value(0.0)).unwrap(), 0.0);
        assert_eq!(extended80(&extended80_value(20.0)).unwrap(), 20.0);
        assert_eq!(extended80(&extended80_value(2.5)).unwrap(), 2.5);
        assert_eq!(extended80(&extended80_value(-3.25)).unwrap(), -3.25);
        // The engine's bytes for 100.0, observed in a real slot (HP割合).
        let observed = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc8, 0x05, 0x40];
        assert_eq!(extended80(&observed).unwrap(), 100.0);
        assert!(extended80(&[0; 4]).is_none());
    }

    #[test]
    fn slot_member_names_are_strict() {
        assert_eq!(native_slot_index("GAMESAVEDATA0"), Some(0));
        assert_eq!(native_slot_index("GAMESAVEDATA49"), Some(49));
        assert_eq!(native_slot_index("gamesavedata49"), Some(49));
        assert_eq!(native_slot_index("GAMESAVEDATA"), None);
        assert_eq!(native_slot_index("GAMESAVEDATAx"), None);
        assert_eq!(native_slot_index("GAMESAVEDATA-1"), None);
        assert_eq!(native_slot_index("STATUSSAVEDATA1"), None);
        assert_eq!(native_slot_index("save:__savescr0.gal"), None);
    }

    /// Builds a minimal stored-only VF container (version 100) with one member.
    fn build_vf(members: &[(&str, &[u8])]) -> Vec<u8> {
        const SEED: u32 = 0x75d6_ee39;
        fn next_key(state: &mut u32) -> u32 {
            *state = state.wrapping_mul(5).wrapping_add(SEED);
            *state
        }
        let mut names = Vec::new();
        let mut header = Vec::new();
        header.extend_from_slice(b"vf");
        header.extend_from_slice(&100u32.to_le_bytes());
        header.extend_from_slice(&(members.len() as u32).to_le_bytes());
        let mut name_key = 0;
        for (name, _) in members {
            let raw = SHIFT_JIS.encode(name).0;
            names.push(raw.len());
            header.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            for byte in raw.iter() {
                header.push(byte ^ (next_key(&mut name_key) as u8));
            }
        }
        // Directory end depends only on the entry count, so offsets can be
        // computed before writing the offset table.
        let directory_size = header.len() + (members.len() + 1) * 8 + members.len() * 10;
        let mut offsets = Vec::new();
        let mut cursor = directory_size;
        for (_, payload) in members {
            offsets.push(cursor);
            cursor += payload.len();
        }
        offsets.push(cursor);
        let mut offset_key = 0;
        for offset in offsets {
            let mask = next_key(&mut offset_key);
            header.extend_from_slice(&((offset as u32) ^ mask).to_le_bytes());
            header.extend_from_slice(&0u32.to_le_bytes());
        }
        for _ in members {
            header.push(1); // stored, not compressed
        }
        header.extend_from_slice(&vec![0u8; members.len() * 8]);
        for _ in members {
            header.push(0); // flag
        }
        assert_eq!(header.len(), directory_size);
        for (_, payload) in members {
            header.extend_from_slice(payload);
        }
        header
    }

    #[test]
    fn reads_slots_from_a_vf_save_container() {
        let first = synthetic_member(
            "01. 17/03/11 08:43  LV1 精霊域",
            "ノベルシステム\\システムメニュー\\セーブ.lsb",
            &[record("LV", 0, &[], 1, &[int_value(1)])],
        );
        let second = synthetic_member(
            "49. 17/06/11 11:33  LV11 艾斯",
            "ノベルシステム\\システムメニュー\\セーブ.lsb",
            &[
                record("LV", 0, &[], 1, &[int_value(11)]),
                record("所持金", 0, &[], 1, &[int_value(2482)]),
            ],
        );
        let container = build_vf(&[
            ("GAMESAVEDATA0", &first),
            ("GAMESAVEDATA1", &second),
            ("STATUSSAVEDATA", b"noise"),
        ]);
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "livemaker-save-container-{}-{unique}.dat",
            std::process::id()
        ));
        fs::write(&path, &container).unwrap();
        let mut archive = SaveArchive::open(&path).unwrap();
        assert_eq!(archive.slot_numbers(), vec![0, 1]);
        let captions = archive.captions();
        assert_eq!(captions[0].1, "01. 17/03/11 08:43  LV1 精霊域");
        assert_eq!(captions[1].1, "49. 17/06/11 11:33  LV11 艾斯");
        let slot = archive.read_slot(1).unwrap();
        assert_eq!(slot.slot, 1);
        assert_eq!(slot.integer("LV"), Some(11));
        assert_eq!(slot.integer("所持金"), Some(2482));
        assert!(archive.read_slot(2).is_err());
        fs::remove_file(&path).unwrap();
    }

    fn typed_record(kind: u8, name: &str, rank: u32, dims: &[u32], values: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = vec![kind];
        push_cp932_string(&mut bytes, name);
        bytes.extend_from_slice(&rank.to_le_bytes());
        for &dim in dims {
            bytes.extend_from_slice(&dim.to_le_bytes());
        }
        bytes.extend_from_slice(&(values.len() as u32).to_le_bytes());
        for value in values {
            bytes.extend_from_slice(value);
        }
        bytes.extend_from_slice(&[0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x00]);
        bytes
    }

    #[test]
    fn decodes_counted_v200_and_v202_tables_empty_strings_and_execution_frames() {
        for version in [200u32, 202u32] {
            let mut member = Vec::new();
            member.extend_from_slice(&version.to_le_bytes());
            push_cp932_string(&mut member, "150. Village");
            push_cp932_string(&mut member, "ノベルシステム\\システムメニュー\\セーブ.lsb");
            member.extend_from_slice(&0u32.to_le_bytes()); // header label
            // Simulated component tree containing an embedded .lsb followed by .lsc/.gal strings.
            push_cp932_string(&mut member, "noise_component.lsb");
            member.extend_from_slice(&99u32.to_le_bytes());
            push_cp932_string(&mut member, "ノベルシステム\\メッセージボックス\\アイドル時.lsc");
            push_cp932_string(&mut member, "グラフィック\\背景.gal");
            member.extend_from_slice(&[0u8; 8]);
            // Execution context & call stack tail immediately before the variable table.
            push_cp932_string(&mut member, "ノベルシステム\\システムメニュー\\セーブ.lsb");
            member.extend_from_slice(&4u32.to_le_bytes());
            member.extend_from_slice(&[0u8; 14]);
            push_cp932_string(&mut member, "00000FDC.lsb");
            member.extend_from_slice(&7u32.to_le_bytes());
            member.extend_from_slice(&[0u8; 19]);
            member.extend_from_slice(&1u32.to_le_bytes()); // call stack depth
            push_cp932_string(&mut member, "0000001C.lsb");
            member.extend_from_slice(&996u32.to_le_bytes());
            member.extend_from_slice(&[0u8; 16]);
            // Counted variable table with leading kind bytes and 7-byte trailers.
            let records = [
                typed_record(4, "CGBASEDIR", 0, &[], &[string_value("")]),
                typed_record(1, "整数ゼロ", 0, &[], &[int_value(0)]),
                typed_record(2, "割合", 0, &[], &[extended80_value(100.0)]),
                typed_record(3, "既読", 0, &[], &[vec![1]]),
                typed_record(
                    4,
                    "名前配列",
                    1,
                    &[2],
                    &[string_value(""), string_value("菲娜")],
                ),
            ];
            member.extend_from_slice(&(records.len() as u32).to_le_bytes());
            for rec in &records {
                member.extend_from_slice(rec);
            }
            member.extend_from_slice(&[0x32, 0x00, 0x00, 0x00]);

            let header = parse_header(&member).unwrap();
            assert_eq!(header.version, version);
            let (table_offset, variables) = parse_variable_table(&member).unwrap();
            let frames = parse_execution_frames(&member, header.end, table_offset);
            assert_eq!(
                frames,
                vec![
                    SaveFrame {
                        script: "ノベルシステム\\システムメニュー\\セーブ.lsb".into(),
                        line: 4,
                    },
                    SaveFrame {
                        script: "00000FDC.lsb".into(),
                        line: 7,
                    },
                    SaveFrame {
                        script: "0000001C.lsb".into(),
                        line: 996,
                    },
                ]
            );
            assert_eq!(variables.len(), 5);
            assert_eq!(variables[0].name, "CGBASEDIR");
            assert_eq!(variables[0].kind, 4);
            assert_eq!(variables[0].values, vec![SaveValue::Str(String::new())]);
            assert_eq!(variables[1].kind, 1);
            assert_eq!(variables[1].values, vec![SaveValue::Int(0)]);
            assert_eq!(variables[2].values, vec![SaveValue::Float(100.0)]);
            assert_eq!(variables[3].values, vec![SaveValue::Flag(true)]);
            assert_eq!(
                variables[4].values,
                vec![SaveValue::Str(String::new()), SaveValue::Str("菲娜".into())]
            );

            let slot = SaveSlot {
                version: header.version,
                slot: 1,
                caption: header.caption,
                script: header.script,
                label: header.label,
                frames,
                table_offset,
                variables,
            };
            // Automatically skips the save menu script and picks the gameplay frame.
            assert_eq!(
                slot.recommended_target(|s| s.eq_ignore_ascii_case("00000FDC.lsb")
                    || s.contains("セーブ.lsb")),
                Some("00000FDC.lsb:7".into())
            );
            // When header.script is a non-menu chart, header script:label wins.
            let mut explicit = slot.clone();
            explicit.script = "chapter2.lsb".into();
            explicit.label = 42;
            assert_eq!(
                explicit.recommended_target(|s| s == "chapter2.lsb"),
                Some("chapter2.lsb:42".into())
            );
        }
    }
}
