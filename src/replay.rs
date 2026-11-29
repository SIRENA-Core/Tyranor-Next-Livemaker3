//! Incremental evaluation for interactive callers. A shorter or divergent history reboots
//! the interpreter, as does replacing the underlying archive or its external index.
use crate::{
    archive::{self, Archive, Result},
    script::Scene,
    GameSession, Input, MAX_INPUTS,
};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(PartialEq, Eq)]
struct FileStamp {
    inode: u64,
    device: u64,
    length: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl FileStamp {
    fn read(path: &Path) -> Result<Self> {
        let m =
            fs::symlink_metadata(path).map_err(|e| format!("Reading {}: {e}", path.display()))?;
        if !m.is_file() {
            return Err("Expected a regular game file".into());
        }
        Ok(Self {
            inode: m.ino(),
            device: m.dev(),
            length: m.len(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        })
    }
}

#[derive(PartialEq, Eq)]
struct GameFiles {
    path: PathBuf,
    dat: FileStamp,
    ext: Option<FileStamp>,
}

impl GameFiles {
    fn read(path: &Path) -> Result<Self> {
        let dat = FileStamp::read(path)?;
        let ext = archive::sibling(path, "ext")?
            .as_deref()
            .map(FileStamp::read)
            .transpose()?;
        Ok(Self {
            path: path.to_owned(),
            dat,
            ext,
        })
    }
}

struct Cached {
    files: GameFiles,
    history: Vec<Input>,
    session: GameSession,
}

pub(crate) struct ReplayCache {
    game: Option<Cached>,
    revision: u64,
}

impl ReplayCache {
    pub const fn new() -> Self {
        Self {
            game: None,
            revision: 0,
        }
    }
    pub fn clear(&mut self) {
        self.game = None;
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
            Some(game) if same_files && inputs.starts_with(&game.history) => game,
            _ => {
                if !same_files {
                    self.revision = self.revision.wrapping_add(1);
                }
                let session =
                    Archive::open(path).and_then(|mut archive| GameSession::open(&mut archive));
                match session {
                    Ok(session) => Cached {
                        session,
                        files,
                        history: vec![],
                    },
                    Err(error) => return Err(error),
                }
            }
        };
        for input in &inputs[cached.history.len()..] {
            if let Err(error) = cached.session.step(input) {
                return Err(error);
            }
        }
        cached.history = inputs;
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
}
