use crate::{archive::Archive, find_game, replay::ReplayCache, script::VmSnapshot, Input};
use jni::objects::{JByteArray, JClass};
use jni::sys::jbyteArray;
use jni::JNIEnv;
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::Mutex,
};

static REPLAY: Mutex<ReplayCache> = Mutex::new(ReplayCache::new());
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;

fn utf8(env: &JNIEnv, value: &JByteArray) -> Result<String, String> {
    if env.get_array_length(value).map_err(|e| e.to_string())? > 16384 {
        return Err("Path is too long".into());
    }
    String::from_utf8(env.convert_byte_array(value).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}

fn game(env: &JNIEnv, folder: &JByteArray) -> Result<Archive, String> {
    Archive::open(&find_game(Path::new(&utf8(env, folder)?))?)
}

/// Resolves the native `save.dat` to read. An explicit absolute path wins;
/// otherwise the two locations the original game writes are probed.
fn save_file(env: &JNIEnv, folder: &JByteArray, save: &JByteArray) -> Result<PathBuf, String> {
    let supplied = utf8(env, save)?;
    if !supplied.trim().is_empty() {
        let path = PathBuf::from(supplied.trim());
        if !path.is_absolute() {
            return Err("Save path must be absolute".into());
        }
        return Ok(path);
    }
    let folder = PathBuf::from(utf8(env, folder)?);
    for name in ["save.dat", "全CG存档/save.dat"] {
        let candidate = folder.join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("No save.dat in the game folder".into())
}

/// Serializes a scene exactly like [`NativeScene.evaluate`] does, so the host
/// can feed it through the same Java scene pipeline.
fn scene_bytes(scene: &crate::script::Scene, revision: u64) -> Result<Vec<u8>, String> {
    #[derive(serde::Serialize)]
    struct Response<'s> {
        #[serde(flatten)]
        scene: &'s crate::script::Scene,
        archive_revision: String,
    }
    serde_json::to_vec(&Response {
        scene,
        archive_revision: revision.to_string(),
    })
    .map_err(|e| e.to_string())
}

fn response(env: &JNIEnv, bytes: &[u8]) -> jbyteArray {
    if env.exception_check().unwrap_or(true) {
        return std::ptr::null_mut();
    }
    env.byte_array_from_slice(bytes)
        .map(|b| b.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

fn error_bytes(error: String) -> Vec<u8> {
    serde_json::json!({"error": error}).to_string().into_bytes()
}

fn jni_bytes(env: &JNIEnv, f: impl FnOnce() -> Result<Vec<u8>, String>) -> jbyteArray {
    let bytes = match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(error)) => error_bytes(error),
        Err(_) => error_bytes("Internal native runtime panic".into()),
    };
    response(env, &bytes)
}

#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_setSaveDir(
    env: JNIEnv,
    _class: JClass,
    save_dir: JByteArray,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let dir = utf8(&env, &save_dir).ok().and_then(|value| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
        });
        if let Ok(mut replay) = REPLAY.lock() {
            replay.set_save_root(dir);
        }
    }));
}

#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_findGameArchive(
    env: JNIEnv,
    _class: JClass,
    folder: JByteArray,
) -> jbyteArray {
    jni_bytes(&env, || {
        let archive_path = find_game(Path::new(&utf8(&env, &folder)?))?;
        let mut archive = Archive::open(&archive_path)?;
        let _ = archive.read("live.lpb")?;
        serde_json::to_vec(&serde_json::json!({
            "path": archive_path.display().to_string(),
        }))
        .map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_evaluate(
    env: JNIEnv,
    _class: JClass,
    folder: JByteArray,
    history: JByteArray,
) -> jbyteArray {
    jni_bytes(&env, || {
        let count = env.get_array_length(&history).map_err(|e| e.to_string())? as usize;
        if count > 128 * 1024 {
            return Err("Saved history exceeds 128 KiB".into());
        }
        let encoded = env
            .convert_byte_array(&history)
            .map_err(|e| e.to_string())?;
        let inputs: Vec<Input> = serde_json::from_slice(&encoded).map_err(|e| e.to_string())?;
        let path = find_game(Path::new(&utf8(&env, &folder)?))?;
        let mut replay = REPLAY.lock().map_err(|_| "Unavailable game session")?;
        let (scene, revision) = replay.evaluate(&path, inputs)?;
        scene_bytes(scene, revision)
    })
}

/// `inspectSave(FOLDER, SAVE_PATH)` returns the native `save.dat` slots as
/// JSON: `{"save_path": "...", "slots": [{"slot": 49, "caption": "..."}]}`.
/// An empty `SAVE_PATH` probes `<folder>/save.dat` and
/// `<folder>/全CG存档/save.dat`. Decoding failures come back as
/// `{"error": "..."}` instead of throwing.
#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_inspectSave(
    env: JNIEnv,
    _class: JClass,
    folder: JByteArray,
    save: JByteArray,
) -> jbyteArray {
    jni_bytes(&env, || {
        let path = save_file(&env, &folder, &save)?;
        let mut saves = crate::save::SaveArchive::open(&path)?;
        let slots: Vec<serde_json::Value> = saves
            .captions()
            .into_iter()
            .map(|(slot, caption)| serde_json::json!({"slot": slot, "caption": caption}))
            .collect();
        serde_json::to_vec(&serde_json::json!({
            "save_path": path.display().to_string(),
            "slots": slots,
        }))
        .map_err(|e| e.to_string())
    })
}

/// `jumpSave(FOLDER, SAVE_PATH, SLOT, TARGET)` starts a session from one
/// decoded native save slot (variables imported after the initialization
/// chart), jumps to `TARGET` (`script.lsb[:LINE]`, empty = map dispatcher) and
/// installs it as the active session, so later `evaluate` calls continue from
/// the imported scene. Returns the same JSON payload as `evaluate`.
#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_jumpSave(
    env: JNIEnv,
    _class: JClass,
    folder: JByteArray,
    save: JByteArray,
    slot: jni::sys::jint,
    target: JByteArray,
) -> jbyteArray {
    jni_bytes(&env, || {
        if slot < 0 {
            return Err("Save slot must not be negative".into());
        }
        let folder_path = utf8(&env, &folder)?;
        let game_path = find_game(Path::new(&folder_path))?;
        let save_path = save_file(&env, &folder, &save)?;
        let target = utf8(&env, &target)?;
        if target.len() > 4096 {
            return Err("Target script name is too long".into());
        }
        let mut replay = REPLAY.lock().map_err(|_| "Unavailable game session")?;
        let (scene, revision) = replay.import_save(&game_path, &save_path, slot, &target)?;
        scene_bytes(scene, revision)
    })
}

#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_currentScene(
    env: JNIEnv,
    _class: JClass,
    folder: JByteArray,
) -> jbyteArray {
    jni_bytes(&env, || {
        let path = find_game(Path::new(&utf8(&env, &folder)?))?;
        let mut replay = REPLAY.lock().map_err(|_| "Unavailable game session")?;
        let (scene, revision) = replay.current_scene(&path)?;
        scene_bytes(scene, revision)
    })
}

#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_step(
    env: JNIEnv,
    _class: JClass,
    folder: JByteArray,
    input: JByteArray,
) -> jbyteArray {
    jni_bytes(&env, || {
        let count = env.get_array_length(&input).map_err(|e| e.to_string())? as usize;
        if count > 128 * 1024 {
            return Err("Input action exceeds 128 KiB".into());
        }
        let encoded = env.convert_byte_array(&input).map_err(|e| e.to_string())?;
        let action: Input = serde_json::from_slice(&encoded).map_err(|e| e.to_string())?;
        let path = find_game(Path::new(&utf8(&env, &folder)?))?;
        let mut replay = REPLAY.lock().map_err(|_| "Unavailable game session")?;
        let (scene, revision) = replay.step(&path, action)?;
        scene_bytes(scene, revision)
    })
}

#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_snapshot(
    env: JNIEnv,
    _class: JClass,
    save_slot: jni::sys::jint,
) -> jbyteArray {
    jni_bytes(&env, || {
        let replay = REPLAY.lock().map_err(|_| "Unavailable game session")?;
        let snap = replay.snapshot((save_slot >= 0).then_some(save_slot))?;
        serde_json::to_vec(&snap).map_err(|e| e.to_string())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_restoreSnapshot(
    env: JNIEnv,
    _class: JClass,
    folder: JByteArray,
    snapshot: JByteArray,
) -> jbyteArray {
    jni_bytes(&env, || {
        let count = env.get_array_length(&snapshot).map_err(|e| e.to_string())? as usize;
        if count == 0 || count > MAX_SNAPSHOT_BYTES {
            return Err("Snapshot size is invalid".into());
        }
        let encoded = env
            .convert_byte_array(&snapshot)
            .map_err(|e| e.to_string())?;
        let snap: VmSnapshot = serde_json::from_slice(&encoded).map_err(|e| e.to_string())?;
        let path = find_game(Path::new(&utf8(&env, &folder)?))?;
        let mut replay = REPLAY.lock().map_err(|_| "Unavailable game session")?;
        let (scene, revision) = replay.restore_snapshot(&path, snap)?;
        scene_bytes(scene, revision)
    })
}

#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_clearSession(
    _env: JNIEnv,
    _class: JClass,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Ok(mut replay) = REPLAY.lock() {
            replay.clear();
        }
    }));
}

#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_asset(
    env: JNIEnv,
    _class: JClass,
    folder: JByteArray,
    member: JByteArray,
) -> jbyteArray {
    match catch_unwind(AssertUnwindSafe(|| {
        game(&env, &folder)?.read(&utf8(&env, &member)?)
    })) {
        Ok(Ok(bytes)) => response(&env, &bytes),
        _ => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_tyranor_next_livemaker_NativeScene_pixels(
    mut env: JNIEnv,
    _class: JClass,
    folder: JByteArray,
    member: JByteArray,
    frame: jni::sys::jint,
) -> jni::sys::jintArray {
    let result = match catch_unwind(AssertUnwindSafe(|| {
        let path = utf8(&env, &member)?;
        let mut archive = game(&env, &folder)?;
        let image = crate::artwork(&mut archive, &path, frame.max(0) as u32)?;
        let count = image.rgba.len() / 4;
        let len = i32::try_from(count + 2).map_err(|_| "Image exceeds JNI array size".to_owned())?;
        let array = env.new_int_array(len).map_err(|e| e.to_string())?;
        env.set_int_array_region(&array, 0, &[image.width as i32, image.height as i32])
            .map_err(|e| e.to_string())?;
        let mut chunk = [0i32; 1024];
        let mut index = 2;
        for bytes in image.rgba.chunks(4 * chunk.len()) {
            let n = bytes.len() / 4;
            for (out, px) in chunk.iter_mut().zip(bytes.chunks_exact(4)) {
                *out = i32::from_be_bytes([px[3], px[0], px[1], px[2]]);
            }
            env.set_int_array_region(&array, index, &chunk[..n])
                .map_err(|e| e.to_string())?;
            index += n as i32;
        }
        Ok::<_, String>(array.into_raw())
    })) {
        Ok(res) => res,
        Err(_) => Err("Internal native runtime panic".into()),
    };
    result.unwrap_or_else(|e| {
        if !env.exception_check().unwrap_or(true) {
            let _ = env.throw_new("java/lang/IllegalArgumentException", e);
        }
        std::ptr::null_mut()
    })
}
