//! Incremental evaluation for interactive callers. A shorter or divergent history reboots
//! the interpreter, as does replacing the underlying archive or its external index.
use crate::{
    archive::{self, Archive, Result},
    save::SaveArchive,
    script::{Scene, VmSnapshot},
    GameSession, Input, MAX_INPUTS,
};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
#[cfg(not(unix))]
use std::time::SystemTime;

#[cfg(unix)]
#[derive(PartialEq, Eq)]
struct FileStamp {
    inode: u64,
    device: u64,
    length: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

#[cfg(not(unix))]
#[derive(PartialEq, Eq)]
struct FileStamp {
    length: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
}

impl FileStamp {
    fn read(path: &Path) -> Result<Self> {
        let m =
            fs::symlink_metadata(path).map_err(|e| format!("Reading {}: {e}", path.display()))?;
        if !m.is_file() {
            return Err("Expected a regular game file".into());
        }
        #[cfg(unix)]
        {
            Ok(Self {
                inode: m.ino(),
                device: m.dev(),
                length: m.len(),
                mtime: (m.mtime(), m.mtime_nsec()),
                ctime: (m.ctime(), m.ctime_nsec()),
            })
        }
        #[cfg(not(unix))]
        {
            Ok(Self {
                length: m.len(),
                modified: m.modified().ok(),
                created: m.created().ok(),
            })
        }
    }
}

#[derive(PartialEq, Eq)]
struct GameFiles {
    path: PathBuf,
    dat: FileStamp,
    ext: Option<FileStamp>,
    parts: Vec<FileStamp>,
}

impl GameFiles {
    fn read(path: &Path) -> Result<Self> {
        let dat = FileStamp::read(path)?;
        let ext = archive::sibling(path, "ext")?
            .as_deref()
            .map(FileStamp::read)
            .transpose()?;
        let parts = archive::split_siblings(path)?
            .iter()
            .map(|part| FileStamp::read(part))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            path: path.to_owned(),
            dat,
            ext,
            parts,
        })
    }
}

struct Cached {
    files: GameFiles,
    /// `Some(inputs)` while the session matches a replayable input prefix
    /// (<= `MAX_INPUTS`), or `None` once live stepping exceeds the legacy limit.
    history: Option<Vec<Input>>,
    session: GameSession,
}

pub(crate) struct ReplayCache {
    game: Option<Cached>,
    revision: u64,
    save_root: Option<PathBuf>,
}

impl ReplayCache {
    pub const fn new() -> Self {
        Self {
            game: None,
            revision: 0,
            save_root: None,
        }
    }
    pub fn clear(&mut self) {
        self.game = None;
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn set_save_root(&mut self, save_root: Option<PathBuf>) {
        if self.save_root != save_root {
            self.save_root = save_root;
            self.game = None;
        }
    }

    /// Starts a session from a decoded native `save.dat` slot and installs it
    /// as the cached one. The imported position becomes the empty-history
    /// origin, so later [`ReplayCache::evaluate`] or [`ReplayCache::step`] calls
    /// continue interactively from it.
    ///
    /// When `target` is empty, the resume chart/line is resolved automatically
    /// from the decoded `GAMESAVEDATA` header and execution frames.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn import_save(
        &mut self,
        path: &Path,
        save_path: &Path,
        slot: i32,
        target: &str,
    ) -> Result<(&Scene, u64)> {
        let files = GameFiles::read(path)?;
        let mut saves = SaveArchive::open(save_path)?;
        let slot = saves.read_slot(slot)?;
        let mut archive = Archive::open(path)?;
        let mut session = GameSession::open_with_save_root(&mut archive, self.save_root.as_deref())?;
        let explicit = (!target.trim().is_empty()).then_some(target.trim());
        session.import_save_slot(&slot, explicit)?;
        let same_files = self.game.as_ref().is_some_and(|g| g.files == files);
        if !same_files {
            self.revision = self.revision.wrapping_add(1);
        }
        let cached = Cached {
            files,
            // The imported position is the origin of the host's empty history.
            history: Some(vec![]),
            session,
        };
        Ok((self.game.insert(cached).session.scene(), self.revision))
    }

    /// Returns the currently cached scene when the archive files are unchanged,
    /// or opens a fresh session otherwise.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn current_scene(&mut self, path: &Path) -> Result<(&Scene, u64)> {
        let files = match GameFiles::read(path) {
            Ok(files) => files,
            Err(error) => {
                self.game = None;
                return Err(error);
            }
        };
        if self.game.as_ref().is_some_and(|g| g.files == files) {
            return Ok((self.game.as_ref().unwrap().session.scene(), self.revision));
        }
        self.revision = self.revision.wrapping_add(1);
        let save_root = self.save_root.as_deref();
        let session = Archive::open(path)
            .and_then(|mut archive| GameSession::open_with_save_root(&mut archive, save_root))?;
        let cached = Cached {
            files,
            history: Some(vec![]),
            session,
        };
        Ok((self.game.insert(cached).session.scene(), self.revision))
    }

    /// Advances the cached session by a single [`Input`] without any 4096-step
    /// input-history ceiling.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn step(&mut self, path: &Path, input: Input) -> Result<(&Scene, u64)> {
        let files = match GameFiles::read(path) {
            Ok(files) => files,
            Err(error) => {
                self.game = None;
                return Err(error);
            }
        };
        let mut cached = match self.game.take() {
            Some(game) if game.files == files => game,
            _ => return Err("No active game session".into()),
        };
        if let Err(error) = cached.session.step(&input) {
            return Err(error);
        }
        if let Some(history) = &mut cached.history {
            if history.len() < MAX_INPUTS {
                history.push(input);
            } else {
                cached.history = None;
            }
        }
        Ok((self.game.insert(cached).session.scene(), self.revision))
    }

    /// Captures a serializable [`VmSnapshot`] of the active session. When
    /// `save_slot` is `Some(slot)` and `GameSave (0x26)` recorded a snapshot
    /// with an explicit `page`/`label` resume target for that slot, returns it.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn snapshot(&self, save_slot: Option<i32>) -> Result<VmSnapshot> {
        let cached = self
            .game
            .as_ref()
            .ok_or_else(|| "No active game session".to_owned())?;
        if let Some(slot) = save_slot {
            if let Some(snapshot) = cached.session.save_snapshot(slot) {
                return Ok(snapshot);
            }
        }
        cached.session.snapshot()
    }

    /// Opens `path` and restores a serialized [`VmSnapshot`] as the active
    /// cached session.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn restore_snapshot(&mut self, path: &Path, snapshot: VmSnapshot) -> Result<(&Scene, u64)> {
        let files = GameFiles::read(path)?;
        let same_files = self.game.as_ref().is_some_and(|g| g.files == files);
        let mut archive = Archive::open(path)?;
        let session =
            GameSession::from_snapshot_with_save_root(&mut archive, snapshot, self.save_root.as_deref())?;
        if !same_files {
            self.revision = self.revision.wrapping_add(1);
        }
        let cached = Cached {
            files,
            history: Some(vec![]),
            session,
        };
        Ok((self.game.insert(cached).session.scene(), self.revision))
    }

    /// Evaluate `inputs`, reusing the cached session when `inputs` extends its history.
    ///
    /// Every failure path drops the cached session. A rejected step may have advanced the
    /// interpreter partway through the script before reporting an error, so the recorded
    /// history prefix can no longer be trusted to describe the VM's current position. The
    /// next call therefore replays from a fresh `GameSession`.
    pub fn evaluate(&mut self, path: &Path, inputs: Vec<Input>) -> Result<(&Scene, u64)> {
        if inputs.len() > MAX_INPUTS {
            return Err("Input history exceeds limit".into());
        }
        let files = match GameFiles::read(path) {
            Ok(files) => files,
            Err(error) => {
                self.game = None;
                return Err(error);
            }
        };
        let latest = self.game.take();
        let same_files = latest.as_ref().is_some_and(|g| g.files == files);
        let mut cached = match latest {
            Some(game)
                if same_files
                    && game
                        .history
                        .as_deref()
                        .is_some_and(|prefix| inputs.starts_with(prefix)) =>
            {
                game
            }
            _ => {
                if !same_files {
                    self.revision = self.revision.wrapping_add(1);
                }
                let save_root = self.save_root.as_deref();
                let session = Archive::open(path).and_then(|mut archive| {
                    GameSession::open_with_save_root(&mut archive, save_root)
                });
                match session {
                    Ok(session) => Cached {
                        session,
                        files,
                        history: Some(vec![]),
                    },
                    Err(error) => return Err(error),
                }
            }
        };
        let start = cached.history.as_deref().map_or(0, <[Input]>::len);
        for input in &inputs[start..] {
            if let Err(error) = cached.session.step(input) {
                return Err(error);
            }
        }
        cached.history = Some(inputs);
        Ok((self.game.insert(cached).session.scene(), self.revision))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn demo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("demo/game.dat")
    }

    fn fresh_json(path: &Path, inputs: &[Input]) -> String {
        let mut session = GameSession::open(&mut Archive::open(path).unwrap()).unwrap();
        for input in inputs {
            session.step(input).unwrap();
        }
        serde_json::to_string(session.scene()).unwrap()
    }

    #[test]
    fn replays_divergent_histories_and_recovers_after_a_rejected_input() {
        let path = demo();
        let mut cache = ReplayCache::new();
        let menu = vec![Input::Button(-1)];
        assert_eq!(
            cache.evaluate(&path, menu.clone()).unwrap().0.choices.len(),
            2
        );
        let route = |choice| vec![Input::Button(-1), Input::Button(choice)];
        assert!(cache
            .evaluate(&path, route(0))
            .unwrap()
            .0
            .text
            .contains("lantern"));
        assert!(cache
            .evaluate(&path, route(1))
            .unwrap()
            .0
            .text
            .contains("hear the ferry"));
        assert!(cache.evaluate(&path, route(3)).is_err());
        let (_, rev) = cache.evaluate(&path, menu).unwrap();
        cache.clear();
        assert_ne!(rev, cache.evaluate(&path, vec![]).unwrap().1);
    }

    #[test]
    fn failed_step_invalidates_the_cached_session() {
        let path = demo();
        let mut cache = ReplayCache::new();
        let prefix = vec![Input::Button(-1), Input::Button(0)];
        let (first, before) = cache.evaluate(&path, prefix.clone()).unwrap();
        let first = serde_json::to_string(first).unwrap();
        assert!(first.contains("lantern"));
        assert!(!first.contains("\"finished\":true"));

        // Stepping past the ending advances the VM to the finished scene before the extra
        // input is rejected. The cached history still points at the ending's predecessor,
        // so keeping the session would serve that advanced scene to a `prefix` retry.
        let mut overrun = prefix.clone();
        overrun.extend([Input::Button(-1), Input::Button(-1)]);
        assert!(cache.evaluate(&path, overrun).is_err());
        assert!(cache.game.is_none());

        let (retried, after) = cache.evaluate(&path, prefix.clone()).unwrap();
        assert_eq!(serde_json::to_string(retried).unwrap(), first);
        assert_eq!(
            serde_json::to_string(retried).unwrap(),
            fresh_json(&path, &prefix)
        );
        assert_ne!(after, before, "a discarded session must be rebuilt");
        assert!(!retried.finished, "the stale session had already finished");

        // A history that diverges from the discarded prefix also replays from the start.
        let alternate = vec![Input::Button(-1), Input::Button(1)];
        assert!(cache
            .evaluate(&path, alternate.clone())
            .unwrap()
            .0
            .text
            .contains("hear the ferry"));
        assert_eq!(
            serde_json::to_string(cache.evaluate(&path, alternate).unwrap().0).unwrap(),
            fresh_json(&path, &[Input::Button(-1), Input::Button(1)])
        );
    }

    #[test]
    fn replacing_the_game_file_invalidates_the_cached_session() {
        let source = demo();
        let directory = std::env::temp_dir().join(format!(
            "livemaker-replay-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("game.dat");
        fs::copy(&source, &path).unwrap();
        let mut cache = ReplayCache::new();
        let history = vec![Input::Button(-1)];
        let (_, unchanged) = cache.evaluate(&path, history.clone()).unwrap();
        let (scene, again) = cache.evaluate(&path, history.clone()).unwrap();
        assert_eq!(scene.choices.len(), 2);
        assert_eq!(again, unchanged, "an unmodified file must stay cached");

        // Same bytes, new timestamps: the file identity changed, so the stamp must miss.
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
            .unwrap();
        drop(file);
        let (scene, touched) = cache.evaluate(&path, history).unwrap();
        assert_eq!(scene.choices.len(), 2);
        assert_ne!(touched, unchanged);
        fs::remove_dir_all(&directory).unwrap();
    }

    /// Stored-only VF container, matching the native save.dat layout.
    fn save_container(members: &[(&str, &[u8])]) -> Vec<u8> {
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
            let raw = encoding_rs::SHIFT_JIS.encode(name).0;
            names.push(raw.len());
            header.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            for byte in raw.iter() {
                header.push(byte ^ (next_key(&mut name_key) as u8));
            }
        }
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
        header.extend(std::iter::repeat_n(1, members.len()));
        header.extend(vec![0u8; members.len() * 8]);
        header.extend(std::iter::repeat_n(0, members.len()));
        assert_eq!(header.len(), directory_size);
        for (_, payload) in members {
            header.extend_from_slice(payload);
        }
        header
    }

    /// One `GAMESAVEDATA` member with a caption, script and one integer.
    fn save_member(script: &str) -> Vec<u8> {
        let mut member = Vec::new();
        member.extend_from_slice(&200u32.to_le_bytes());
        let (caption, _, _) = encoding_rs::SHIFT_JIS.encode("49. 17/06/11 11:33  LV11");
        member.extend_from_slice(&(caption.len() as u32).to_le_bytes());
        member.extend_from_slice(&caption);
        let (script, _, _) = encoding_rs::SHIFT_JIS.encode(script);
        member.extend_from_slice(&(script.len() as u32).to_le_bytes());
        member.extend_from_slice(&script);
        member.extend_from_slice(&[0u8; 11]);
        // Variable record: name length + CP932 name + rank 0 + count 1 + int + trailer.
        let (name, _, _) = encoding_rs::SHIFT_JIS.encode("LV");
        member.extend_from_slice(&(name.len() as u32).to_le_bytes());
        member.extend_from_slice(&name);
        member.extend_from_slice(&0u32.to_le_bytes());
        member.extend_from_slice(&1u32.to_le_bytes());
        member.extend_from_slice(&11i32.to_le_bytes());
        member.extend_from_slice(&0u16.to_le_bytes());
        member.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        member.extend_from_slice(&[0, 1]);
        member
    }

    fn temporary_save(label: &str, members: &[(&str, &[u8])]) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "livemaker-import-{label}-{}-{unique}.dat",
            std::process::id()
        ));
        fs::write(&path, save_container(members)).unwrap();
        path
    }

    #[test]
    fn imports_a_native_slot_and_continues_from_its_position() {
        let game = demo();
        let member = save_member("gamemain.lsb");
        let save = temporary_save("slot", &[("GAMESAVEDATA7", &member)]);
        let mut cache = ReplayCache::new();
        // An empty target falls back to the chart recorded in the save header.
        let (scene, _) = cache.import_save(&game, &save, 7, "").unwrap();
        let imported = serde_json::to_string(scene).unwrap();
        assert_eq!(imported, fresh_json(&game, &[]));
        // The imported position is the origin of the empty host history.
        let (again, _) = cache.evaluate(&game, vec![]).unwrap();
        assert_eq!(serde_json::to_string(again).unwrap(), imported);
        // Later inputs continue from the imported scene, not from the game start.
        let (next, _) = cache.evaluate(&game, vec![Input::Button(-1)]).unwrap();
        assert_eq!(next.choices.len(), 2);

        // A slot that the container does not hold fails without installing a session.
        assert!(cache.import_save(&game, &save, 8, "").is_err());
        fs::remove_file(&save).unwrap();
    }

    #[test]
    fn native_import_requires_valid_slot_data() {
        let game = demo();
        let save = temporary_save("bad", &[("STATUSSAVEDATA", b"noise")]);
        let mut cache = ReplayCache::new();
        assert!(cache.import_save(&game, &save, 0, "gamemain.lsb").is_err());
        assert!(
            cache.game.is_none(),
            "a failed import must not cache a session"
        );
        fs::remove_file(&save).unwrap();
    }

    #[test]
    fn the_same_history_serializes_identically_across_sessions() {
        let path = demo();
        let history = vec![Input::Button(-1), Input::Button(1)];
        let expected = fresh_json(&path, &history);
        assert_eq!(expected, fresh_json(&path, &history));
        let mut cache = ReplayCache::new();
        assert_eq!(
            serde_json::to_string(cache.evaluate(&path, history).unwrap().0).unwrap(),
            expected
        );
    }

    #[test]
    fn imported_native_save_persists_through_snapshot_and_continues_via_step() {
        let game = demo();
        // Build a v202 counted member whose header script is a save menu, while
        // the execution frame tail points at gamemain.lsb:0.
        let mut member = Vec::new();
        member.extend_from_slice(&202u32.to_le_bytes());
        let push_s = |buf: &mut Vec<u8>, text: &str| {
            let (raw, _, _) = encoding_rs::SHIFT_JIS.encode(text);
            buf.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            buf.extend_from_slice(&raw);
        };
        push_s(&mut member, "1. Imported");
        push_s(&mut member, "ノベルシステム\\システムメニュー\\セーブ.lsb");
        member.extend_from_slice(&0u32.to_le_bytes());
        push_s(&mut member, "gamemain.lsb");
        member.extend_from_slice(&0u32.to_le_bytes());
        member.extend_from_slice(&[0u8; 8]);
        // Counted table with 1 string variable.
        member.extend_from_slice(&1u32.to_le_bytes());
        member.push(4);
        push_s(&mut member, "CGBASEDIR");
        member.extend_from_slice(&0u32.to_le_bytes());
        member.extend_from_slice(&1u32.to_le_bytes());
        push_s(&mut member, "");
        member.extend_from_slice(&[0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x00]);

        let save = temporary_save("v202", &[("GAMESAVEDATA12", &member)]);
        let mut cache = ReplayCache::new();
        let (scene, _) = cache.import_save(&game, &save, 12, "").unwrap();
        let imported_json = serde_json::to_string(scene).unwrap();
        assert_eq!(imported_json, fresh_json(&game, &[]));

        // Step forward with ReplayCache::step, snapshot, clear cache, and restore.
        let (choices_scene, _) = cache.step(&game, Input::Button(-1)).unwrap();
        assert_eq!(choices_scene.choices.len(), 2);
        let choices_json = serde_json::to_string(choices_scene).unwrap();
        let snapshot_bytes = serde_json::to_vec(&cache.snapshot(None).unwrap()).unwrap();
        cache.clear();

        let decoded: VmSnapshot = serde_json::from_slice(&snapshot_bytes).unwrap();
        let (restored, _) = cache.restore_snapshot(&game, decoded).unwrap();
        assert_eq!(serde_json::to_string(restored).unwrap(), choices_json);

        // Continuing via step() after restoring must reach the chosen branch.
        let (after, _) = cache.step(&game, Input::Button(0)).unwrap();
        assert!(after.text.contains("lantern"));
        fs::remove_file(&save).unwrap();
    }

    #[test]
    fn variable_schema_disambiguates_any_empty_string_without_cgbasedir_hardcoding() {
        let slot = crate::save::SaveSlot {
            version: 200,
            slot: 0,
            caption: String::new(),
            script: "main.lsb".into(),
            label: 0,
            frames: Vec::new(),
            table_offset: 0,
            variables: vec![
                crate::save::SaveVariable {
                    name: "CUSTOM_BASE_DIR".into(),
                    kind: 1,
                    rank: 0,
                    dims: Vec::new(),
                    count: 1,
                    values: vec![crate::save::SaveValue::Int(0)],
                },
                crate::save::SaveVariable {
                    name: "KEEP_INT".into(),
                    kind: 1,
                    rank: 0,
                    dims: Vec::new(),
                    count: 1,
                    values: vec![crate::save::SaveValue::Int(0)],
                },
                crate::save::SaveVariable {
                    name: "IS_FLAG".into(),
                    kind: 1,
                    rank: 0,
                    dims: Vec::new(),
                    count: 1,
                    values: vec![crate::save::SaveValue::Int(1)],
                },
            ],
        };
        let schema = std::collections::HashMap::from([
            ("CUSTOM_BASE_DIR".to_owned(), 4u8),
            ("KEEP_INT".to_owned(), 1u8),
            ("IS_FLAG".to_owned(), 3u8),
        ]);
        let state = crate::save_state_with_kinds(&slot, &schema);
        assert_eq!(
            state[0],
            (
                "CUSTOM_BASE_DIR".into(),
                4,
                crate::script::ImportedValue::Str(String::new())
            )
        );
        assert_eq!(
            state[1],
            ("KEEP_INT".into(), 1, crate::script::ImportedValue::Int(0))
        );
        assert_eq!(
            state[2],
            ("IS_FLAG".into(), 3, crate::script::ImportedValue::Flag(true))
        );
    }
}
