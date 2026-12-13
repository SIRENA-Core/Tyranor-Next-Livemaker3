use livemaker_android::archive::{key, Archive};
use livemaker_android::{evaluate, find_game};
use std::path::{Path, PathBuf};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("demo/game.dat")
}

#[test]
fn reads_live_project_and_artwork_from_the_same_vf() {
    let path = fixture();
    assert_eq!(
        find_game(path.parent().unwrap()).unwrap(),
        std::fs::canonicalize(&path).unwrap()
    );
    let mut archive = Archive::open(&path).unwrap();
    assert_eq!(archive.version, 102);
    let project = archive.read("LIVE.LPB").unwrap();
    assert_eq!(u32::from_le_bytes(project[..4].try_into().unwrap()), 117);
    let png = archive.read("GRAPHICS/harbor.png").unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 640);
    assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 480);
}

#[test]
fn both_real_script_branches_keep_their_identity() {
    let mut archive = Archive::open(&fixture()).unwrap();
    let initial = evaluate(&mut archive, &[]).unwrap();
    assert_eq!(initial.title.as_deref(), Some("Tidal Signals"));
    assert!(initial.text.contains("last ferry"));
    assert_eq!(
        key(&initial.background.unwrap()).unwrap(),
        "graphics/harbor.png"
    );
    assert!(initial.choices.is_empty());
    let [dialogue] = initial.message_layers.as_deref().unwrap() else {
        panic!("expected one original message box");
    };
    assert!(dialogue.visible);
    assert_eq!(dialogue.text, initial.text);
    assert_eq!(
        (dialogue.x, dialogue.y, dialogue.width, dialogue.height),
        (30, 345, 580, 105)
    );
    assert_eq!(dialogue.style.color, "#EAF5FF");
    assert_eq!(dialogue.style.background_color.as_deref(), Some("#19202A"));
    assert_eq!(dialogue.style.font_size, 20);
    assert_eq!(dialogue.style.line_spacing, 6);
    assert_eq!(dialogue.style.margin_left, 14);
    let menu = evaluate(&mut archive, &[-1]).unwrap();
    assert_eq!(menu.choices, ["Follow the lighthouse", "Wait on the pier"]);
    let layout = menu.choice_menu.as_ref().unwrap();
    assert_eq!((layout.x, layout.y), (Some(38), Some(218)));
    assert_eq!(layout.style.margin_left, 18);
    assert_eq!(layout.style.margin_top, 12);
    assert_eq!(layout.rows[0].index, Some(0));
    assert_eq!(layout.rows[1].index, Some(1));
    for (index, expected) in ["lantern on the steps", "hear the ferry"]
        .iter()
        .enumerate()
    {
        let ending = evaluate(&mut archive, &[-1, index as i32]).unwrap();
        assert!(ending.text.contains(expected), "{ending:?}");
        assert_eq!(ending.message_layers.as_ref().unwrap()[0].text, ending.text);
        assert!(
            evaluate(&mut archive, &[-1, index as i32, -1])
                .unwrap()
                .finished
        );
    }
    assert!(evaluate(&mut archive, &[0]).is_err());
    assert!(evaluate(&mut archive, &[-1, 2]).is_err());
    assert!(evaluate(&mut archive, &[-1, -1]).is_err());
}

#[test]
fn unsafe_member_paths_are_rejected() {
    for name in ["../x", "a/../b", "C:\\escape", "/absolute", "./x", "a//b"] {
        assert!(key(name).is_err(), "{name:?}");
    }
}

#[test]
fn appended_windows_executable_uses_relative_vf_offsets() {
    let local = fixture()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("build/test-data");
    std::fs::create_dir_all(&local).unwrap();
    let path = local.join(format!("embedded-{}.exe", std::process::id()));
    let mut bytes = b"MZ-test-stub".to_vec();
    let base = bytes.len() as u32;
    bytes.extend_from_slice(&std::fs::read(fixture()).unwrap());
    bytes.extend_from_slice(&base.to_le_bytes());
    bytes.extend_from_slice(b"lv");
    std::fs::write(&path, &bytes).unwrap();
    let mut archive = Archive::open(&path).unwrap();
    assert!(evaluate(&mut archive, &[])
        .unwrap()
        .text
        .contains("last ferry"));
    bytes.truncate(bytes.len() - 10);
    std::fs::write(&path, bytes).unwrap();
    assert!(Archive::open(&path).is_err());
    std::fs::remove_file(path).unwrap();
}
