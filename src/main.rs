use livemaker_android::{archive::Archive, find_game, save::SaveArchive, GameSession, Input};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

const USAGE: &str = "Usage: livemaker-runtime list GAME | eval GAME [next|CHOICE|JSON ...] | jump GAME SCRIPT[:LINE] [next|CHOICE|JSON ...] | jump-init GAME INIT SCRIPT[:LINE] | inspect-save SAVE_DAT_OR_DIR [SLOT] | jump-save GAME SAVE_DAT_OR_DIR SLOT [TARGET[:LINE]] [next|CHOICE|JSON ...] | play GAME";

/// Resolves the argument to a native `save.dat`: a directory is searched for
/// `save.dat`, anything else is used as-is.
fn save_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_dir() {
        return Ok(path.to_owned());
    }
    let mut found = None;
    for item in std::fs::read_dir(path).map_err(|e| format!("Reading save folder: {e}"))? {
        let item = item.map_err(|e| e.to_string())?;
        if item.file_name().eq_ignore_ascii_case("save.dat") {
            found = Some(item.path());
        }
    }
    found.ok_or_else(|| format!("No save.dat in {}", path.display()))
}

/// `inspect-save SAVE_DAT_OR_DIR [SLOT]`: prints one slot as JSON, or the slot
/// index (one JSON object per line) when no slot is given.
fn inspect_save(path: &Path, args: &mut impl Iterator<Item = String>) -> Result<(), String> {
    let mut saves = SaveArchive::open(&save_path(path)?)?;
    match args.next() {
        None => {
            let lines: Vec<String> = saves
                .captions()
                .into_iter()
                .map(|(slot, caption)| {
                    serde_json::to_string(&serde_json::json!({"slot": slot, "caption": caption}))
                        .map_err(|e| e.to_string())
                })
                .collect::<Result<_, _>>()?;
            println!("{}", lines.join("\n"));
        }
        Some(slot) => {
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            let slot: i32 = slot.parse().map_err(|_| USAGE)?;
            let decoded = saves.read_slot(slot)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&decoded.to_json()).map_err(|e| e.to_string())?
            );
        }
    }
    Ok(())
}

/// Walks the scene like the developer `jump` command does.
fn apply_inputs(session: &mut GameSession, args: impl Iterator<Item = String>) -> Result<(), String> {
    for arg in args {
        let input = if arg == "next" {
            Input::Button(-1)
        } else {
            serde_json::from_str(&arg).map_err(|e| e.to_string())?
        };
        session.step(&input)?;
    }
    println!(
        "{}",
        serde_json::to_string(session.scene()).map_err(|e| e.to_string())?
    );
    Ok(())
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_default();
    let path = args.next().ok_or(USAGE)?;
    let path = Path::new(&path);
    if cmd == "inspect-save" {
        return inspect_save(path, &mut args);
    }
    let file = if path.is_dir() {
        find_game(path)?
    } else {
        path.to_owned()
    };
    let mut archive = Archive::open(&file)?;
    match cmd.as_str() {
        "list" if args.next().is_none() => {
            for e in archive.entries() {
                println!("{}", e.name);
            }
        }
        "eval" => {
            let mut session = GameSession::open(&mut archive)?;
            apply_inputs(&mut session, args)?;
        }
        "jump" => {
            let script = args.next().ok_or(USAGE)?;
            let mut session = GameSession::open(&mut archive)?;
            session.jump_to(&script)?;
            apply_inputs(&mut session, args)?;
        }
        "jump-init" => {
            let init = args.next().ok_or(USAGE)?;
            let script = args.next().ok_or(USAGE)?;
            let mut session = GameSession::open(&mut archive)?;
            session.jump_with_init(Some(&init), &script)?;
            apply_inputs(&mut session, args)?;
        }
        "jump-save" => {
            // jump-save GAME SAVE_DAT_OR_DIR SLOT [TARGET[:LINE]] [inputs...]
            let save_file = args.next().ok_or(USAGE)?;
            let slot: i32 = args.next().ok_or(USAGE)?.parse().map_err(|_| USAGE)?;
            let mut saves = SaveArchive::open(&save_path(Path::new(&save_file))?)?;
            let slot = saves.read_slot(slot)?;
            let names: Vec<String> = archive.entries().map(|entry| entry.name.clone()).collect();
            let has = |want: &str| names.iter().any(|name| name.eq_ignore_ascii_case(want));
            // The game main chart declares the engine's system variables and
            // builds the standard window components before the field starts.
            let init = ["ゲームメイン.lsb", r"ノベルシステム\■初期化.lsb"]
                .into_iter()
                .find(|name| has(name));
            // The map dispatcher chart selects the field chart from 場所番号;
            // starting at its first branch renders the saved map. Fall back to
            // the chart recorded in the save header for projects without it.
            let default_target = if has("00000E83.lsb") {
                "00000E83.lsb:6".to_owned()
            } else {
                format!("{}:0", slot.script)
            };
            let mut target = default_target.clone();
            let mut inputs = Vec::new();
            let mut rest = args.peekable();
            if let Some(first) = rest.peek() {
                if first == "next" || first.starts_with('{') {
                    // No explicit target: use the map dispatcher.
                } else {
                    target = rest.next().unwrap();
                }
            }
            inputs.extend(rest);
            let state = livemaker_android::save_state(&slot);
            let mut session = GameSession::open(&mut archive)?;
            session.jump_with_state(init, &target, &state)?;
            apply_inputs(&mut session, inputs.into_iter())?;
        }
        "play" if args.next().is_none() => {
            let mut session = GameSession::open(&mut archive)?;
            let mut input_lines = io::stdin().lock().lines();
            let mut output = io::stdout().lock();
            loop {
                serde_json::to_writer(&mut output, session.scene()).map_err(|e| e.to_string())?;
                writeln!(&mut output)
                    .and_then(|()| output.flush())
                    .map_err(|e| e.to_string())?;
                let Some(line) = input_lines.next() else {
                    break;
                };
                let line = line.map_err(|e| e.to_string())?;
                session.step(&serde_json::from_str(&line).map_err(|e| e.to_string())?)?;
            }
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            std::process::ExitCode::FAILURE
        }
    }
}
