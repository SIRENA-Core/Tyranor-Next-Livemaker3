#[cfg(target_os = "android")]
mod android;
pub mod archive;
mod cinema;
pub mod gal;
pub mod menu;
pub mod project;
pub mod save;
#[cfg(any(target_os = "android", test))]
mod replay;
pub mod script;

use archive::{key, Archive, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MAX_INPUTS: usize = 4096;
const MAX_SCRIPTS_BYTES: usize = 32 * 1024 * 1024;

/// The runtime module's directory contract is a single file named game.dat.
/// CLI inspection additionally accepts an explicit standalone DAT or appended EXE.
pub fn find_game(dir: &Path) -> Result<PathBuf> {
    let dir = dir
        .canonicalize()
        .map_err(|e| format!("Game folder: {e}"))?;
    let mut matches = Vec::new();
    for item in std::fs::read_dir(&dir).map_err(|e| format!("Reading game folder: {e}"))? {
        let item = item.map_err(|e| e.to_string())?;
        if item.file_name().eq_ignore_ascii_case("game.dat") {
            if !item.file_type().map_err(|e| e.to_string())?.is_file() {
                return Err("game.dat must be a regular file".into());
            }
            matches.push(item.path());
        }
    }
    match matches.len() {
        1 => Ok(matches.remove(0)),
        0 => Err("No game.dat in the game folder".into()),
        _ => Err("Ambiguous game.dat filename".into()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Input {
    Button(i32),
    Text { text: Vec<String> },
    Cancel { cancel: bool },
    Slider { slider: String, value: i32 },
}

pub struct GameSession {
    vm: script::Vm,
    scene: script::Scene,
    project_title: String,
    width: i32,
    height: i32,
}

impl GameSession {
    pub fn open(archive: &mut Archive) -> Result<Self> {
        let project = project::Project::parse(&archive.read("live.lpb")?)?;
        let mut vm = script::Vm::new(&project.entry).map_err(|e| e.to_string())?;
        // The container's parent is the game folder holding livemaker-saves/.
        // A bare relative file name has no usable parent; keep the slot bridge off.
        if let Some(folder) = archive.source().parent().filter(|path| !path.as_os_str().is_empty()) {
            vm.set_game_folder(folder);
        }
        let width = project.width;
        let height = project.height;
        vm.set_screen_size(width, height)
            .map_err(|e| e.to_string())?;
        for (name, value) in project.settings {
            vm.set_project_value(&name, value)
                .map_err(|e| e.to_string())?;
        }
        let paths: Vec<_> = archive.entries().map(|e| e.name.clone()).collect();
        let mut total = 0;
        for path in paths {
            let canonical = key(&path)?;
            let Some((_, ext)) = canonical.rsplit_once('.') else {
                continue;
            };
            if ext == "gal" {
                if let Ok((width, height, frames)) = image_dimensions(archive, &path) {
                    vm.insert_image_size(&path, width as i32, height as i32)
                        .map_err(|e| e.to_string())?;
                    vm.insert_image_frames(&path, frames)
                        .map_err(|e| e.to_string())?;
                }
                continue;
            }
            if !matches!(ext, "lsb" | "lpm" | "txt" | "tsv") {
                continue;
            }
            let bytes = archive.read(&path)?;
            total += bytes.len();
            if total > MAX_SCRIPTS_BYTES {
                return Err("Script and resource tables exceed the memory budget".into());
            }
            let result = match ext {
                "lsb" => vm.insert_script(&path, &bytes),
                "lpm" => vm.insert_preview_menu(
                    &path,
                    menu::parse(&path, &bytes).map_err(|e| format!("{path}: {e}")),
                ),
                _ => vm.insert_text_resource(&path, &bytes),
            };
            result.map_err(|e| format!("{path}: {e}"))?;
        }
        let scene = vm.advance(None).map_err(|e| e.to_string())?.clone();
        let mut session = Self {
            vm,
            scene,
            project_title: project.title,
            width,
            height,
        };
        session.set_project_metadata();
        Ok(session)
    }

    fn set_project_metadata(&mut self) {
        self.scene.canvas_width = self.width;
        self.scene.canvas_height = self.height;
        if self.scene.title.is_none() {
            self.scene.title = Some(self.project_title.clone());
        }
    }

    /// Restarts the interpreter at an arbitrary script; developer/testing aid.
    pub fn jump_to(&mut self, script: &str) -> Result<&script::Scene> {
        self.jump_with_init(None, script)
    }

    /// Starts `target` after optionally running `init`; `target` may be
    /// `script.lsb` or `script.lsb:LINE/LABEL`.
    pub fn jump_with_init(&mut self, init: Option<&str>, target: &str) -> Result<&script::Scene> {
        self.jump_with_state(init, target, &[])
    }

    /// Like [`GameSession::jump_with_init`], but imports decoded native save
    /// variables after the initialization chart and before `target` starts.
    pub fn jump_with_state(
        &mut self,
        init: Option<&str>,
        target: &str,
        state: &[(String, u8, script::ImportedValue)],
    ) -> Result<&script::Scene> {
        let (path, line) = split_target(target)?;
        let scene = self
            .vm
            .start_at_target_with(init, path, line, state)
            .map_err(|e| e.to_string())?;
        self.scene = scene.clone();
        self.set_project_metadata();
        Ok(&self.scene)
    }

    /// Imports the variables of a decoded native save slot, mapping arrays to
    /// the interpreter's nested [`script::ImportedValue`] representation.
    pub fn import_save_variables(
        &mut self,
        slot: &save::SaveSlot,
        target: &str,
    ) -> Result<&script::Scene> {
        let state = save_state(slot);
        self.jump_with_state(None, target, &state)
    }

    pub fn scene(&self) -> &script::Scene {
        &self.scene
    }

    pub fn step(&mut self, input: &Input) -> Result<&script::Scene> {
        if self.scene.finished {
            return Err("Scene has already finished".into());
        }
        let scene = match input {
            Input::Button(-1)
                if self.scene.choices.is_empty() && self.scene.text_input.is_none() =>
            {
                self.vm.advance(None)
            }
            Input::Button(choice)
                if *choice >= 0
                    && (*choice as usize) < self.scene.choices.len()
                    && self.scene.text_input.is_none() =>
            {
                self.vm.advance(Some(*choice as usize))
            }
            Input::Text { text }
                if self.scene.text_input.is_some()
                    && text.len() <= 32
                    && text.iter().all(|s| s.len() <= 4096) =>
            {
                self.vm.submit_text(Some(text))
            }
            Input::Cancel { cancel: true } if self.scene.text_input.is_some() => {
                self.vm.submit_text(None)
            }
            Input::Slider { slider, value }
                if self.scene.text_input.is_none()
                    && self.scene.sliders.iter().any(|item| item.name == *slider) =>
            {
                self.vm.set_slider(slider, *value)
            }
            _ => return Err("Unexpected input for the current scene".into()),
        }
        .map_err(|e| e.to_string())?;
        self.scene = scene.clone();
        self.set_project_metadata();
        Ok(&self.scene)
    }
}

/// Splits `script.lsb:LINE` into its path and line (0 when absent).
pub fn split_target(target: &str) -> Result<(&str, u32)> {
    Ok(match target.rsplit_once(':') {
        Some((path, line)) if line.chars().all(|c| c.is_ascii_digit()) => {
            (path, line.parse::<u32>().map_err(|e| e.to_string())?)
        }
        _ => (target, 0),
    })
}

/// Converts a decoded native save slot into interpreter variable state.
pub fn save_state(slot: &save::SaveSlot) -> Vec<(String, u8, script::ImportedValue)> {
    slot.variables
        .iter()
        .map(|variable| {
            // `CGBASEDIR` is an empty string in the original engine, but an empty
            // string and integer 0 share the same 4-byte body in GAMESAVEDATA.
            // Importing it as int 0 makes CREATECG prepend "0" to every artwork
            // path (`CGBASEDIR ++ source`), which breaks shop/map backgrounds.
            if variable.name == "CGBASEDIR"
                && variable.rank == 0
                && variable.kind == 1
                && matches!(variable.values.first(), Some(save::SaveValue::Int(0)))
            {
                return (
                    variable.name.clone(),
                    4,
                    script::ImportedValue::Str(String::new()),
                );
            }
            let value = import_value(&variable.values, &variable.dims, variable.rank as usize);
            (variable.name.clone(), variable.kind, value)
        })
        .collect()
}

/// Rebuilds nested arrays from the engine's row-major flat value list.
fn import_value(values: &[save::SaveValue], dims: &[u32], rank: usize) -> script::ImportedValue {
    if rank == 0 {
        return match values.first() {
            Some(value) => import_scalar(value),
            None => script::ImportedValue::Int(0),
        };
    }
    let row = dims[rank..].iter().map(|&dim| dim as usize).product::<usize>();
    let row = row.max(1);
    script::ImportedValue::Array(
        values
            .chunks(row)
            .map(|chunk| import_value(chunk, dims, rank - 1))
            .collect(),
    )
}

fn import_scalar(value: &save::SaveValue) -> script::ImportedValue {
    match value {
        save::SaveValue::Int(value) => script::ImportedValue::Int(*value),
        save::SaveValue::Float(value) => script::ImportedValue::Float(*value),
        save::SaveValue::Flag(value) => script::ImportedValue::Flag(*value),
        save::SaveValue::Str(value) => script::ImportedValue::Str(value.clone()),
    }
}

pub fn evaluate(archive: &mut Archive, inputs: &[i32]) -> Result<script::Scene> {
    if inputs.len() > MAX_INPUTS {
        return Err("Input history exceeds limit".into());
    }
    let mut session = GameSession::open(archive)?;
    for &button in inputs {
        session.step(&Input::Button(button))?;
    }
    Ok(session.scene)
}

// Image dimensions are used to place anchored components before any pixels are decoded.
// The frame count tells the script layer whether the image is animated.
fn image_dimensions(archive: &mut Archive, path: &str) -> Result<(u32, u32, u32)> {
    let raw = archive.read(path)?;
    if raw.starts_with(b"LiveCinema") {
        let width = raw.get(13..17).ok_or("Truncated LiveCinema header")?;
        let height = raw.get(17..21).ok_or("Truncated LiveCinema header")?;
        let width = u32::from_le_bytes(width.try_into().unwrap());
        let height = u32::from_le_bytes(height.try_into().unwrap());
        return Ok((width, height, 1));
    }
    let (width, height) = gal::dimensions(&raw)?;
    // An unsupported frame table degrades to a static image instead of hiding it.
    let frames = gal::frame_count(&raw).unwrap_or(1);
    Ok((width, height, frames))
}

pub fn artwork(archive: &mut Archive, path: &str, frame: u32) -> Result<gal::GalImage> {
    let raw = archive.read(path)?;
    if raw.starts_with(b"LiveCinema") {
        cinema::poster(archive, path, &raw)
    } else {
        gal::decode_frame(&raw, frame)
    }
}
