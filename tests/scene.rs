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

#[test]
fn empty_save_name_reentry_does_not_overflow_script_call_stack() {
    use livemaker_android::script::Vm;

    fn push_str(out: &mut Vec<u8>, value: &str) {
        out.extend((value.len() as u32).to_le_bytes());
        out.extend(value.as_bytes());
    }
    fn push_str_expr(out: &mut Vec<u8>, value: &str) {
        out.extend(1u32.to_le_bytes());
        out.push(1);
        push_str(out, "");
        out.extend(1u32.to_le_bytes());
        out.push(4);
        push_str(out, value);
    }
    fn push_int_expr(out: &mut Vec<u8>, value: i32) {
        out.extend(1u32.to_le_bytes());
        out.push(1);
        push_str(out, "");
        out.extend(1u32.to_le_bytes());
        out.push(1);
        out.extend(value.to_le_bytes());
    }
    fn push_assign_str_expr(out: &mut Vec<u8>, dest: &str, value: &str) {
        out.extend(1u32.to_le_bytes());
        out.push(1);
        push_str(out, dest);
        out.extend(1u32.to_le_bytes());
        out.push(4);
        push_str(out, value);
    }
    fn push_assign_int_expr(out: &mut Vec<u8>, dest: &str, value: i32) {
        out.extend(1u32.to_le_bytes());
        out.push(1);
        push_str(out, dest);
        out.extend(1u32.to_le_bytes());
        out.push(1);
        out.extend(value.to_le_bytes());
    }
    fn push_eq_int_expr(out: &mut Vec<u8>, var: &str, value: i32) {
        out.extend(1u32.to_le_bytes());
        out.push(0x0c); // ==
        push_str(out, "");
        out.extend(2u32.to_le_bytes());
        out.push(0);
        push_str(out, var);
        out.push(1);
        out.extend(value.to_le_bytes());
    }
    fn push_eq_str_expr(out: &mut Vec<u8>, var: &str, value: &str) {
        out.extend(1u32.to_le_bytes());
        out.push(0x0c); // ==
        push_str(out, "");
        out.extend(2u32.to_le_bytes());
        out.push(0);
        push_str(out, var);
        out.push(4);
        push_str(out, value);
    }
    fn push_empty_expr(out: &mut Vec<u8>) {
        out.extend(0u32.to_le_bytes());
    }
    fn push_inst(out: &mut Vec<u8>, opcode: u8, line: u32, payload: &[u8]) {
        out.push(opcode);
        out.extend(0u32.to_le_bytes());
        out.push(0);
        out.push(0);
        out.extend(line.to_le_bytes());
        out.extend(payload);
    }

    // Build property mask table (64 opcodes, 19 bytes = 152 property bits per row).
    const ROWS: usize = 64;
    const WIDTH: usize = 19;
    let mut table = vec![0u8; ROWS * WIDTH];
    let mut enable = |opcode: usize, prop: usize| {
        let bit = prop - 1;
        table[opcode * WIDTH + bit / 8] |= 1 << (bit % 8);
    };
    enable(8, 1); // Box: Name
    enable(43, 1); // Edit: Name
    enable(43, 2); // Edit: Parent
    enable(43, 0x33); // Edit: Text
    enable(30, 1); // Button: Name
    enable(30, 2); // Button: Parent
    enable(30, 0x22); // Button: OnClick
    enable(30, 0x33); // Button: Text
    enable(30, 0x94); // Button: HandleKey

    let mut body = Vec::new();
    let mut count = 0u32;
    let mut emit = |opcode: u8, payload: Vec<u8>| {
        push_inst(&mut body, opcode, count + 1, &payload);
        count += 1;
    };

    // 0: Declare done = 0
    let mut p = Vec::new();
    push_str(&mut p, "done");
    p.push(1);
    push_int_expr(&mut p, 0);
    p.push(0);
    emit(15, p);

    // 1: Box "save_dlg"
    let mut p = Vec::new();
    push_str_expr(&mut p, "save_dlg");
    emit(8, p);

    // 2: Edit "save_edit" parent "save_dlg" text ""
    let mut p = Vec::new();
    push_str_expr(&mut p, "save_edit");
    push_str_expr(&mut p, "save_dlg");
    push_str_expr(&mut p, "");
    emit(43, p);

    // 3: Button "save_ok" parent "save_dlg" OnClick "start.lsb:on_ok" text "OK" HandleKey 1
    let mut p = Vec::new();
    push_str_expr(&mut p, "save_ok");
    push_str_expr(&mut p, "save_dlg");
    push_str_expr(&mut p, "start.lsb:on_ok");
    push_str_expr(&mut p, "OK");
    push_int_expr(&mut p, 1);
    emit(30, p);

    // 4: @ActiveCompo = "save_edit"
    let mut p = Vec::new();
    push_assign_str_expr(&mut p, "@ActiveCompo", "save_edit");
    emit(14, p);

    // 5: Label "wait_save"
    let mut p = Vec::new();
    push_str(&mut p, "wait_save");
    emit(3, p);

    // 6: Wait(done == 0, 0, false)
    let mut p = Vec::new();
    push_eq_int_expr(&mut p, "done", 0);
    push_int_expr(&mut p, 0);
    push_empty_expr(&mut p);
    emit(7, p);

    // 7: Terminate
    emit(45, Vec::new());

    // 8: Label "on_ok"
    let mut p = Vec::new();
    push_str(&mut p, "on_ok");
    emit(3, p);

    // 9: GetProperty("save_edit", "TEXT", "entered")
    let mut p = Vec::new();
    push_str_expr(&mut p, "save_edit");
    push_str_expr(&mut p, "TEXT");
    push_str(&mut p, "entered");
    emit(17, p);

    // 10: Jump("start.lsb", line 6 -> Label "wait_save") if entered == ""
    let mut p = Vec::new();
    push_str(&mut p, "start.lsb");
    p.extend(6u32.to_le_bytes());
    push_eq_str_expr(&mut p, "entered", "");
    emit(4, p);

    // 11: done = 1
    let mut p = Vec::new();
    push_assign_int_expr(&mut p, "done", 1);
    emit(14, p);

    // 12: Exit(true)
    let mut p = Vec::new();
    push_int_expr(&mut p, 1);
    emit(6, p);

    let mut lsb = Vec::new();
    lsb.extend(117u32.to_le_bytes());
    lsb.push(0);
    lsb.extend((ROWS as u32).to_le_bytes());
    lsb.extend((WIDTH as u32).to_le_bytes());
    lsb.extend(table);
    lsb.extend(count.to_le_bytes());
    lsb.extend(body);

    let mut vm = Vm::new("start.lsb").unwrap();
    vm.insert_script("start.lsb", &lsb).unwrap();
    let initial = vm.advance(None).unwrap();
    assert!(initial.text_input.is_some());
    for _ in 0..80 {
        let again = vm.submit_text(Some(&[String::new()])).unwrap();
        assert!(again.text_input.is_some());
    }
    let finished = vm.submit_text(Some(&["Chapter 1".into()])).unwrap();
    assert!(finished.finished);
}
