use livemaker_android::{archive::Archive, find_game, GameSession, Input};
use std::io::{self, BufRead, Write};
use std::path::Path;

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let cmd = args.next().unwrap_or_default();
    let usage = "Usage: livemaker-runtime list GAME | eval GAME [next|CHOICE|JSON ...] | jump GAME SCRIPT[:LINE] [next|CHOICE|JSON ...] | jump-init GAME INIT SCRIPT[:LINE] | play GAME";
    let path = args.next().ok_or(usage)?;
    let path = Path::new(&path);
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
        }
        "jump" => {
            let script = args.next().ok_or(usage)?;
            let mut session = GameSession::open(&mut archive)?;
            session.jump_to(&script)?;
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
        }
        "jump-init" => {
            let init = args.next().ok_or(usage)?;
            let script = args.next().ok_or(usage)?;
            let mut session = GameSession::open(&mut archive)?;
            session.jump_with_init(Some(&init), &script)?;
            for arg in args {
                let input = if arg == "next" { Input::Button(-1) } else {
                    serde_json::from_str(&arg).map_err(|e| e.to_string())?
                };
                session.step(&input)?;
            }
            println!("{}", serde_json::to_string(session.scene()).map_err(|e| e.to_string())?);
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
        _ => return Err(usage.into()),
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
