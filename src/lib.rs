#[cfg(target_os = "android")]
mod android;
pub mod archive;
pub mod cinema;
pub mod gal;
pub mod menu;
pub mod project;
pub mod save;
#[cfg(any(target_os = "android", test))]
mod replay;
pub mod script;

use archive::{key, Archive, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const MAX_INPUTS: usize = 4096;
const MAX_SCRIPTS_BYTES: usize = 128 * 1024 * 1024;

/// Discovers the LiveMaker game container inside `dir` without writing to `dir`.
///
/// Search order:
/// 1. `game.dat` (case-insensitive) for backward compatibility with standalone/external VF layouts.
/// 2. Any `<stem>.ext` + `<stem>.dat` pair (excluding `save.ext`) whose index opens with `live.lpb`.
/// 3. Any other `*.dat` (excluding `save.dat`) that opens as a LiveMaker archive with `live.lpb`.
/// 4. Any `*.exe` carrying an appended LiveMaker VF container (`MZ` + trailing `lv` + `live.lpb`).
pub fn find_game(dir: &Path) -> Result<PathBuf> {
    let dir = dir
        .canonicalize()
        .map_err(|e| format!("Game folder: {e}"))?;
    let mut entries = Vec::new();
    for item in std::fs::read_dir(&dir).map_err(|e| format!("Reading game folder: {e}"))? {
        let item = item.map_err(|e| e.to_string())?;
        let file_name = item.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let is_file = item.file_type().map_err(|e| e.to_string())?.is_file();
        entries.push((name.to_ascii_lowercase(), is_file, item.path()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    // 1. Explicit game.dat contract (prefer valid game.dat; keep an invalid game.dat as fallback
    // so an unrelated game.dat does not shadow a valid .ext/.dat, .exe, or loose live.lpb).
    let mut game_dat = Vec::new();
    for (lower, is_file, path) in &entries {
        if lower == "game.dat" {
            if !*is_file {
                return Err("game.dat must be a regular file".into());
            }
            game_dat.push(path.clone());
        }
    }
    let fallback_game_dat = match game_dat.len() {
        1 => {
            let candidate = game_dat.remove(0);
            if is_live_maker_game_archive(&candidate) {
                return Ok(candidate);
            }
            Some(candidate)
        }
        n if n > 1 => return Err("Ambiguous game.dat filename".into()),
        _ => None,
    };

    // 2. External VF index pair: <stem>.ext + <stem>.dat (excluding save.ext).
    let mut ext_pairs = Vec::new();
    for (lower, is_file, path) in &entries {
        if !*is_file || !lower.ends_with(".ext") || lower == "save.ext" {
            continue;
        }
        if let Ok(Some(dat)) = archive::sibling(path, "dat") {
            if is_live_maker_game_archive(&dat) {
                ext_pairs.push(dat);
            }
        }
    }
    if ext_pairs.len() == 1 {
        return Ok(ext_pairs.remove(0));
    }
    if ext_pairs.len() > 1 {
        return Err("Ambiguous LiveMaker .ext/.dat archives in game folder".into());
    }

    // 3. Other standalone *.dat containers (excluding save.dat).
    let mut other_dats = Vec::new();
    for (lower, is_file, path) in &entries {
        if !*is_file || !lower.ends_with(".dat") || lower == "save.dat" {
            continue;
        }
        if is_live_maker_game_archive(path) {
            other_dats.push(path.clone());
        }
    }
    if other_dats.len() == 1 {
        return Ok(other_dats.remove(0));
    }
    if other_dats.len() > 1 {
        return Err("Ambiguous LiveMaker .dat archives in game folder".into());
    }

    // 4. Appended-VF Windows executable (*.exe with MZ header + trailing `lv` + `vf` + `live.lpb`).
    let mut exes = Vec::new();
    for (lower, is_file, path) in &entries {
        if !*is_file || !lower.ends_with(".exe") {
            continue;
        }
        if is_live_maker_game_archive(path) {
            exes.push(path.clone());
        }
    }
    match exes.len() {
        1 => return Ok(exes.remove(0)),
        n if n > 1 => return Err("Ambiguous LiveMaker executables in game folder".into()),
        _ => {}
    }

    // 5. Unpacked / loose-file project folder containing `live.lpb` directly on disk.
    for (lower, is_file, path) in &entries {
        if *is_file && lower == "live.lpb" {
            return Ok(path.clone());
        }
    }

    if let Some(candidate) = fallback_game_dat {
        return Ok(candidate);
    }

    Err(
        "No LiveMaker game archive (game.dat, .ext/.dat, VF .exe, or loose live.lpb) in the game folder"
            .into(),
    )
}

fn is_live_maker_game_archive(path: &Path) -> bool {
    let Ok(archive) = Archive::open_lenient(path) else {
        return false;
    };
    let found = archive
        .entries()
        .any(|entry| entry.name.eq_ignore_ascii_case("live.lpb"));
    found
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Input {
    Button(i32),
    Text { text: Vec<String> },
    Cancel { cancel: bool },
    Slider { slider: String, value: i32 },
    Link { link: usize },
}

pub struct GameSession {
    vm: script::Vm,
    scene: script::Scene,
    project_title: String,
    entry: String,
    script_keys: HashSet<String>,
    width: i32,
    height: i32,
}

impl GameSession {
    fn load_archive(
        archive: &mut Archive,
        save_root: Option<&Path>,
    ) -> Result<(script::Vm, String, String, HashSet<String>, i32, i32)> {
        let project = project::Project::parse(&archive.read("live.lpb")?)?;
        let mut vm = script::Vm::new(&project.entry).map_err(|e| e.to_string())?;
        // The container's parent is the game folder holding livemaker-saves/.
        // A bare relative file name has no usable parent; keep the slot bridge off.
        if let Some(folder) = archive.source().parent().filter(|path| !path.as_os_str().is_empty()) {
            vm.set_game_folder(folder);
        }
        if let Some(root) = save_root {
            vm.set_save_root(root);
        }
        let width = project.width;
        let height = project.height;
        vm.set_screen_size(width, height)
            .map_err(|e| e.to_string())?;
        vm.set_project_title(&project.title)
            .map_err(|e| e.to_string())?;
        for (name, value) in project.settings {
            vm.set_project_value(&name, value)
                .map_err(|e| e.to_string())?;
        }
        let paths: Vec<_> = archive.entries().map(|e| e.name.clone()).collect();
        let mut script_keys = HashSet::new();
        let mut total = 0;
        for path in paths {
            let canonical = key(&path)?;
            vm.insert_archive_entry(&canonical);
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
                "lsb" => {
                    script_keys.insert(canonical);
                    vm.insert_script(&path, &bytes)
                }
                "lpm" => vm.insert_preview_menu(
                    &path,
                    menu::parse(&path, &bytes).map_err(|e| format!("{path}: {e}")),
                ),
                _ => vm.insert_text_resource(&path, &bytes),
            };
            result.map_err(|e| format!("{path}: {e}"))?;
        }
        Ok((vm, project.title, project.entry, script_keys, width, height))
    }

    pub fn open(archive: &mut Archive) -> Result<Self> {
        Self::open_with_save_root(archive, None)
    }

    pub fn open_with_save_root(archive: &mut Archive, save_root: Option<&Path>) -> Result<Self> {
        let (mut vm, project_title, entry, script_keys, width, height) =
            Self::load_archive(archive, save_root)?;
        let scene = vm.advance(None).map_err(|e| e.to_string())?.clone();
        let mut session = Self {
            vm,
            scene,
            project_title,
            entry,
            script_keys,
            width,
            height,
        };
        session.set_project_metadata();
        Ok(session)
    }

    /// Opens an archive and immediately restores a serialized [`script::VmSnapshot`]
    /// without running the project's entry script.
    pub fn from_snapshot(archive: &mut Archive, snapshot: script::VmSnapshot) -> Result<Self> {
        Self::from_snapshot_with_save_root(archive, snapshot, None)
    }

    pub fn from_snapshot_with_save_root(
        archive: &mut Archive,
        snapshot: script::VmSnapshot,
        save_root: Option<&Path>,
    ) -> Result<Self> {
        let (mut vm, project_title, entry, script_keys, width, height) =
            Self::load_archive(archive, save_root)?;
        let scene = vm
            .restore_snapshot(snapshot)
            .map_err(|e| e.to_string())?
            .clone();
        let mut session = Self {
            vm,
            scene,
            project_title,
            entry,
            script_keys,
            width,
            height,
        };
        session.set_project_metadata();
        Ok(session)
    }

    /// Captures the current VM runtime state as a serializable snapshot.
    pub fn snapshot(&self) -> Result<script::VmSnapshot> {
        self.vm.snapshot().map_err(|e| e.to_string())
    }

    /// Returns the snapshot captured at `GameSave (0x26)` for `slot` when the
    /// script specified an explicit `page`/`label` resume destination.
    pub fn save_snapshot(&self, slot: i32) -> Option<script::VmSnapshot> {
        self.vm.save_snapshot(slot).cloned()
    }

    /// Restores a serialized [`script::VmSnapshot`] into this session.
    pub fn restore_snapshot(&mut self, snapshot: script::VmSnapshot) -> Result<&script::Scene> {
        let scene = self
            .vm
            .restore_snapshot(snapshot)
            .map_err(|e| e.to_string())?;
        self.scene = scene.clone();
        self.set_project_metadata();
        Ok(&self.scene)
    }

    pub fn has_script(&self, path: &str) -> bool {
        key(path).is_ok_and(|normalized| self.script_keys.contains(&normalized))
    }

    pub fn declared_variable_kinds(&mut self) -> HashMap<String, u8> {
        self.vm.declared_variable_kinds()
    }

    /// Resolves the default initialization chart and resume target for a decoded
    /// native `save.dat` slot using the project's own entry chart and the slot's
    /// decoded header/call-stack frames (no hardcoded game chart names).
    pub fn import_save_slot(
        &mut self,
        slot: &save::SaveSlot,
        explicit_target: Option<&str>,
    ) -> Result<&script::Scene> {
        let target = match explicit_target.map(str::trim).filter(|t| !t.is_empty()) {
            Some(target) => target.to_owned(),
            None => slot
                .recommended_target(|path| self.has_script(path))
                .unwrap_or_else(|| format!("{}:0", self.entry)),
        };
        let target_key = split_target(&target).and_then(|(path, _)| key(path)).ok();
        let init = self
            .vm
            .startup_init_charts()
            .into_iter()
            .find(|chart| target_key.as_deref() != Some(chart.as_str()))
            .or_else(|| {
                // Fallback for archives whose entry jumps indirectly to a standard
                // initialization chart.
                self.script_keys
                    .iter()
                    .find(|chart| {
                        chart.ends_with("初期化.lsb")
                            && target_key.as_deref() != Some(chart.as_str())
                    })
                    .cloned()
            });
        let declared = self.declared_variable_kinds();
        let state = save_state_with_kinds(slot, &declared);
        self.jump_with_state(init.as_deref(), &target, &state)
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
    /// the interpreter's nested [`script::ImportedValue`] representation and
    /// disambiguating variable types against the project's declared schema.
    pub fn import_save_variables(
        &mut self,
        slot: &save::SaveSlot,
        target: &str,
    ) -> Result<&script::Scene> {
        let declared = self.declared_variable_kinds();
        let state = save_state_with_kinds(slot, &declared);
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
            Input::Link { link }
                if self.scene.text_input.is_none()
                    && self
                        .scene
                        .text_links
                        .iter()
                        .any(|item| item.index == *link) =>
            {
                self.vm.activate_link(*link)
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
    save_state_with_kinds(slot, &HashMap::new())
}

/// Converts a decoded native save slot into interpreter variable state, using
/// `declared_kinds` (from `live.lpb` and compiled `VarNew` declarations) to
/// disambiguate empty strings vs integer 0 or flags when a legacy fallback
/// decode lacked a leading type byte.
pub fn save_state_with_kinds(
    slot: &save::SaveSlot,
    declared_kinds: &HashMap<String, u8>,
) -> Vec<(String, u8, script::ImportedValue)> {
    slot.variables
        .iter()
        .map(|variable| {
            let declared = declared_kinds.get(&variable.name).copied();
            let (kind, values) = disambiguate_variable(variable, declared);
            let value = import_value(&values, &variable.dims, variable.rank as usize);
            (variable.name.clone(), kind, value)
        })
        .collect()
}

fn disambiguate_variable(
    variable: &save::SaveVariable,
    declared_kind: Option<u8>,
) -> (u8, Vec<save::SaveValue>) {
    match declared_kind {
        // Empty CP932 strings (4 zero bytes) and integer 0 share the same raw
        // payload when decoded without a leading type byte.
        Some(4)
            if variable.kind == 1
                && variable
                    .values
                    .iter()
                    .all(|v| matches!(v, save::SaveValue::Int(0))) =>
        {
            (
                4,
                vec![save::SaveValue::Str(String::new()); variable.values.len()],
            )
        }
        Some(3)
            if variable.kind == 1
                && variable
                    .values
                    .iter()
                    .all(|v| matches!(v, save::SaveValue::Int(0 | 1))) =>
        {
            (
                3,
                variable
                    .values
                    .iter()
                    .map(|v| match v {
                        save::SaveValue::Int(n) => save::SaveValue::Flag(*n != 0),
                        other => other.clone(),
                    })
                    .collect(),
            )
        }
        _ => (variable.kind, variable.values.clone()),
    }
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
        let frames = cinema::frame_count(&raw).unwrap_or(1);
        return Ok((width, height, frames));
    }
    let (width, height) = gal::dimensions(&raw)?;
    // An unsupported frame table degrades to a static image instead of hiding it.
    let frames = gal::frame_count(&raw).unwrap_or(1);
    Ok((width, height, frames))
}

pub fn artwork(archive: &mut Archive, path: &str, frame: u32) -> Result<gal::GalImage> {
    let raw = archive.read(path)?;
    if raw.starts_with(b"LiveCinema") {
        cinema::render_frame(archive, path, &raw, frame)
    } else {
        gal::decode_frame(&raw, frame)
    }
}

#[cfg(test)]
mod host_discovery_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "olivemaker-find-game-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn find_game_discovers_appended_vf_exe_and_ignores_save_dat() {
        let dir = temp_dir("exe");
        let demo_bytes =
            std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("demo/game.dat")).unwrap();
        // Put an unrelated save.dat and an unrelated helper.exe in the folder.
        std::fs::write(dir.join("save.dat"), b"vf\x64\x00\x00\x00\x00\x00\x00\x00").unwrap();
        std::fs::write(dir.join("helper.exe"), b"MZ\x90\x00not-a-livemaker-exe").unwrap();
        // Build a synthetic appended-VF executable: MZ prefix + demo VF + [u32 offset]["lv"].
        let mut exe = b"MZ\x90\x00PADDING_HEADER".to_vec();
        let vf_offset = exe.len() as u32;
        exe.extend_from_slice(&demo_bytes);
        exe.extend_from_slice(&vf_offset.to_le_bytes());
        exe.extend_from_slice(b"lv");
        let exe_path = dir.join("SampleGame.exe");
        std::fs::write(&exe_path, exe).unwrap();

        let found = find_game(&dir).unwrap();
        assert_eq!(found.canonicalize().unwrap(), exe_path.canonicalize().unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn find_game_discovers_renamed_dat_when_game_dat_absent() {
        let dir = temp_dir("dat");
        let demo_bytes =
            std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("demo/game.dat")).unwrap();
        let custom = dir.join("story.dat");
        std::fs::write(&custom, demo_bytes).unwrap();
        let found = find_game(&dir).unwrap();
        assert_eq!(found.canonicalize().unwrap(), custom.canonicalize().unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_root_override_reads_captions_outside_game_folder() {
        let dir = temp_dir("saveroot");
        let save_root = dir.join("private_userdata");
        std::fs::create_dir_all(save_root.join("native")).unwrap();
        std::fs::write(
            save_root.join("native/slot-2.json"),
            r#"{"caption":"Slot 2 Private"}"#,
        )
        .unwrap();
        assert_eq!(
            save::read_caption_from_save_root(Some(&save_root), 2),
            "Slot 2 Private"
        );
        assert_eq!(save::read_caption(Some(&dir), 2), "");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
