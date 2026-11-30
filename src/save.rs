//! Native save-slot bridge shared with the Android host.
//!
//! LiveNovel's `GameSave` (0x26), `GameLoad` (0x27) and `GetSaveCaption` (0x1B)
//! operate on the original save UI's numbered slots. The interpreter is
//! deterministic (a position is fully described by its input history), so the
//! host persists one JSON file per slot below
//! `<game folder>/livemaker-saves/native/slot-<N>.json`. The interpreter only
//! needs the caption for `GetSaveCaption`; everything else in the file belongs
//! to the host store and is ignored here.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Highest slot number the bridge accepts. The game's slot menu enumerates 50
/// rows (0-49); the bound is generous enough for other LiveNovel projects while
/// keeping the file name space finite.
pub const MAX_SLOT: i32 = 999;
/// Number of slots the original save/load menus enumerate (`ListSaveCaption`).
pub const LISTED_SLOTS: i32 = 50;
/// A host slot file is dominated by its 128 KiB input history; anything much
/// larger cannot be a slot this runtime wrote.
const MAX_FILE_BYTES: u64 = 256 * 1024;
/// Captions are short menu labels; an oversized value is treated as corrupt.
const MAX_CAPTION_CHARS: usize = 4096;

#[derive(Deserialize)]
struct NativeSlot {
    /// Host stores may grow extra fields; only the caption is read here.
    #[serde(default)]
    caption: Option<String>,
}

/// Path of slot `slot` below the game folder, or `None` for an invalid number.
pub fn slot_path(folder: &Path, slot: i32) -> Option<PathBuf> {
    if !(0..=MAX_SLOT).contains(&slot) {
        return None;
    }
    Some(
        folder
            .join("livemaker-saves")
            .join("native")
            .join(format!("slot-{slot}.json")),
    )
}

/// Caption stored for `slot`, or `""` when the slot is missing or unreadable.
///
/// An empty caption is how the original save UI represents an unused slot: the
/// load script exits when `GetSaveCaption(slot) == ""`.
pub fn read_caption(folder: Option<&Path>, slot: i32) -> String {
    let Some(folder) = folder else {
        return String::new();
    };
    let Some(path) = slot_path(folder, slot) else {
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

fn parse_caption(bytes: &[u8]) -> String {
    let Ok(slot) = serde_json::from_slice::<NativeSlot>(bytes) else {
        return String::new();
    };
    slot.caption
        .filter(|caption| caption.chars().count() <= MAX_CAPTION_CHARS)
        .unwrap_or_default()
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
}
