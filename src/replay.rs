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

    pub fn evaluate(&mut self, path: &Path, inputs: Vec<Input>) -> Result<(&Scene, u64)> {
        if inputs.len() > MAX_INPUTS {
            return Err("Input history exceeds limit".into());
        }
        let files = GameFiles::read(path)?;
        let latest = self.game.take();
        let same_files = latest.as_ref().is_some_and(|g| g.files == files);
        let mut cached = match latest {
            Some(game) if same_files && inputs.starts_with(&game.history) => game,
            _ => {
                if !same_files {
                    self.revision = self.revision.wrapping_add(1);
                }
                Cached {
                    session: GameSession::open(&mut Archive::open(path)?)?,
                    files,
                    history: vec![],
                }
            }
        };
        for input in &inputs[cached.history.len()..] {
            cached.session.step(input)?;
        }
        cached.history = inputs;
        Ok((self.game.insert(cached).session.scene(), self.revision))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replays_divergent_histories_and_recovers_after_a_rejected_input() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("demo/game.dat");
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
}
