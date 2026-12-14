use livemaker_android::{
    archive::Archive,
    find_game, gal, menu,
    project::Project,
    script::{self, Program, Vm},
    GameSession,
};
use miniz_oxide::deflate::compress_to_vec_zlib;
use std::path::Path;

fn pascal(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn push_empty_expr(out: &mut Vec<u8>) {
    out.extend(0u32.to_le_bytes());
}

fn push_int_expr(out: &mut Vec<u8>, val: i32) {
    out.extend(1u32.to_le_bytes());
    out.push(1); // To
    pascal(out, b"");
    out.extend(1u32.to_le_bytes());
    out.push(1); // Int
    out.extend(val.to_le_bytes());
}

fn push_str_expr(out: &mut Vec<u8>, text: &str) {
    out.extend(1u32.to_le_bytes());
    out.push(1); // To
    pascal(out, b"");
    out.extend(1u32.to_le_bytes());
    out.push(4); // Str
    pascal(out, text.as_bytes());
}

fn encode_func_op(opcode: u8, dest: &str, args: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(1u32.to_le_bytes()); // 1 operation
    out.push(0x0b); // Func
    pascal(&mut out, dest.as_bytes());
    out.extend((args.len() as u32).to_le_bytes());
    out.push(opcode);
    for (kind, payload) in args {
        out.push(*kind);
        out.extend_from_slice(payload);
    }
    out
}

fn op_int(v: i32) -> (u8, Vec<u8>) {
    (1, v.to_le_bytes().to_vec())
}

fn op_str(s: &str) -> (u8, Vec<u8>) {
    let encoded = encoding_rs::SHIFT_JIS.encode(s).0;
    let mut buf = (encoded.len() as u32).to_le_bytes().to_vec();
    buf.extend_from_slice(&encoded);
    (4, buf)
}

fn op_var(name: &str) -> (u8, Vec<u8>) {
    let encoded = encoding_rs::SHIFT_JIS.encode(name).0;
    let mut buf = (encoded.len() as u32).to_le_bytes().to_vec();
    buf.extend_from_slice(&encoded);
    (0, buf)
}

fn op_flag(b: bool) -> (u8, Vec<u8>) {
    (3, vec![u8::from(b)])
}

fn build_lsb(version: u32, rows: u32, width: u32, table: Vec<u8>, body: &[u8], count: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(version.to_le_bytes());
    out.push(0); // flags
    out.extend(rows.to_le_bytes());
    out.extend(width.to_le_bytes());
    out.extend(table);
    out.extend(count.to_le_bytes());
    out.extend(body);
    out
}

fn push_cmd(out: &mut Vec<u8>, opcode: u8, line: u32, payload: &[u8]) {
    out.push(opcode);
    out.extend(0u32.to_le_bytes()); // indent
    out.push(0); // muted
    out.push(0); // not_update
    out.extend(line.to_le_bytes());
    out.extend(payload);
}

#[test]
fn parses_real_pylivemaker_reference_fixtures_when_present() {
    let data_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pylivemaker/tests/data");
    if !data_dir.is_dir() {
        return;
    }

    // 1. Real LSB files from pylivemaker tests (note: live.lpb in pylivemaker/tests/data is a 0-byte placeholder)
    for name in ["00000001.lsb", "gamemain.lsb"] {
        let lsb_bytes = std::fs::read(data_dir.join(name)).unwrap();
        let program = Program::parse(&lsb_bytes).unwrap();
        assert!((103..=117).contains(&program.version));
        assert!(program.command_count() > 0);
    }

    // 2. Real VF archives (standalone .dat and appended-VF .exe)
    for name in ["test.dat", "test.exe"] {
        let mut arc = Archive::open_lenient(&data_dir.join(name)).unwrap();
        let entries: Vec<String> = arc.entries().map(|e| e.name.clone()).collect();
        for entry in entries {
            let _content = arc.read(&entry).unwrap();
        }
    }
}

#[test]
fn lpb_parses_all_livemaker2_and_3_versions_103_through_117() {
    for version in [103u32, 105, 106, 109, 110, 113, 114, 116, 117] {
        let mut data = Vec::new();
        data.extend(version.to_le_bytes());
        pascal(&mut data, b"TestTitle");
        data.extend(800u32.to_le_bytes()); // width
        data.extend(600u32.to_le_bytes()); // height
        data.extend([0u8; 8]); // unk2
        pascal(&mut data, b"start.lsb");
        if version > 0x6D {
            pascal(&mut data, b"exit.lsb");
        }
        pascal(&mut data, b"C:\\proj");
        data.extend(0u32.to_le_bytes()); // unk3
        data.push(1); // bool1
        if version >= 0x6A {
            data.push(0); // bool2
        }
        if version >= 0x6D {
            pascal(&mut data, b".wav.ogg");
        }
        if version >= 0x71 {
            data.push(0); // bool3
        }
        if version >= 0x72 {
            data.push(0); // bool4
        }
        if version >= 0x74 {
            data.push(1); // bool5
        }
        pascal(&mut data, b"Insert disc");
        pascal(&mut data, b"Quit?");
        data.extend(2u32.to_le_bytes()); // 2 settings
        // Int setting
        data.push(1);
        pascal(&mut data, b"Score");
        data.extend(42i32.to_le_bytes());
        // Float setting (+0.0 in x87 80-bit extended)
        data.push(2);
        pascal(&mut data, b"ZeroF");
        data.extend([0u8; 10]);

        let project = Project::parse(&data).unwrap();
        assert_eq!(project.version, version);
        assert_eq!(project.title, "TestTitle");
        assert_eq!((project.width, project.height), (800, 600));
        assert_eq!(project.entry, "start.lsb");
        assert_eq!(
            project.exit_lsb.as_deref(),
            if version > 0x6D { Some("exit.lsb") } else { None }
        );
        assert_eq!(
            project.audio_formats,
            if version >= 0x6D {
                ".wav.ogg"
            } else {
                ".wav.wma.ogg.mid.mp3"
            }
        );
        assert_eq!(project.insert_disk_prompt, "Insert disc");
        assert_eq!(project.exit_prompt, "Quit?");
        assert_eq!(project.settings.len(), 2);
    }
}

#[test]
fn unpacked_loose_directory_project_discovers_and_runs_with_title_and_file_exists() {
    let dir = std::env::temp_dir().join(format!(
        "olivemaker-unpacked-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("data")).unwrap();

    // Build minimal LPB v117
    let mut lpb = Vec::new();
    lpb.extend(117u32.to_le_bytes());
    pascal(&mut lpb, b"LooseProject");
    lpb.extend(640u32.to_le_bytes());
    lpb.extend(480u32.to_le_bytes());
    lpb.extend([0u8; 8]);
    pascal(&mut lpb, b"start.lsb");
    pascal(&mut lpb, b"");
    pascal(&mut lpb, b"");
    lpb.extend([0u8; 6]);
    pascal(&mut lpb, b".ogg");
    lpb.extend([0u8; 3]);
    pascal(&mut lpb, b"");
    pascal(&mut lpb, b"");
    lpb.extend(0u32.to_le_bytes());
    std::fs::write(dir.join("live.lpb"), lpb).unwrap();
    std::fs::write(dir.join("data/readme.bin"), b"hello").unwrap();

    // Build start.lsb that terminates cleanly.
    let mut body = Vec::new();
    push_cmd(&mut body, 0x2d, 0, &[]); // Terminate
    let lsb = build_lsb(117, 64, 1, vec![0; 64], &body, 1);
    std::fs::write(dir.join("start.lsb"), lsb).unwrap();

    let found = find_game(&dir).unwrap();
    assert!(found.file_name().unwrap().eq_ignore_ascii_case("live.lpb"));
    let mut arc = Archive::open(&found).unwrap();
    assert_eq!(arc.read("data/readme.bin").unwrap(), b"hello");

    let session = GameSession::open(&mut arc).unwrap();
    assert_eq!(session.scene().title.as_deref(), Some("LooseProject"));
    assert!(session.scene().finished);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn lsb_version_103_parses_all_version_gated_commands_and_tpword_v099_v100_v101() {
    // Build a v103 (LiveMaker 2) script exercising Wait, Flip, TextIns(TpWord100),
    // MovieStop, CallHist, GameSave, PropMotion, FormatHist with v103 layouts.
    let mut body = Vec::new();
    let mut line = 0u32;

    // 0x07 Wait (v103: condition, time — NO stop_event)
    let mut p = Vec::new();
    push_int_expr(&mut p, 1);
    push_int_expr(&mut p, 10);
    push_cmd(&mut body, 0x07, line, &p);
    line += 1;

    // 0x0D Flip (v103: wipe..source — NO stop_event, NO difference_only)
    let mut p = Vec::new();
    for _ in 0..4 {
        push_empty_expr(&mut p);
    }
    p.extend(0u32.to_le_bytes()); // targets count = 0
    for _ in 0..4 {
        // delete, param1, param2, source (>0x64)
        push_empty_expr(&mut p);
    }
    push_cmd(&mut body, 0x0d, line, &p);
    line += 1;

    // 0x14 TextIns with TpWord100 (TWdOpeVar has NO unk3, NO link_name, uses LiveParser expr!)
    let mut tp = b"TpWord100".to_vec();
    tp.extend(0u32.to_le_bytes()); // 0 decorators
    tp.extend(1u32.to_le_bytes()); // 1 glyph
    tp.push(0x07); // TWdOpeVar
    tp.extend(0u32.to_le_bytes()); // decorator index
    push_str_expr(&mut tp, "v100_ok"); // LiveParser var_name_params
    let mut p = Vec::new();
    pascal(&mut p, &tp);
    push_str_expr(&mut p, "box"); // target
    push_int_expr(&mut p, 1); // hist
    push_int_expr(&mut p, 0); // wait (NO stop_event on v103)
    push_cmd(&mut body, 0x14, line, &p);
    line += 1;

    // 0x14 TextIns with TpWord101 (TWdOpeVar has unk3 + link_name + LiveParser expr)
    let mut tp101 = b"TpWord101".to_vec();
    tp101.extend(0u32.to_le_bytes()); // 0 decorators
    tp101.extend(1u32.to_le_bytes()); // 1 glyph
    tp101.push(0x07);
    tp101.extend(0u32.to_le_bytes()); // decorator
    tp101.extend(0u32.to_le_bytes()); // unk3 (> 100)
    pascal(&mut tp101, b""); // link_name (100 < ver < 105)
    push_str_expr(&mut tp101, "v101_ok");
    let mut p = Vec::new();
    pascal(&mut p, &tp101);
    push_str_expr(&mut p, "box");
    push_int_expr(&mut p, 1);
    push_int_expr(&mut p, 0);
    push_cmd(&mut body, 0x14, line, &p);
    line += 1;

    // 0x14 TextIns with TpWord099 (< 100: decorator outline is u8, no unk10/unk11)
    let mut tp099 = b"TpWord099".to_vec();
    tp099.extend(1u32.to_le_bytes()); // 1 decorator
    tp099.extend(1u32.to_le_bytes()); // count
    tp099.extend(u32::MAX.to_le_bytes()); // color
    tp099.extend(u32::MAX.to_le_bytes()); // shadow
    tp099.extend(16u32.to_le_bytes()); // size
    tp099.push(0); // style
    tp099.push(0); // edge
    tp099.push(0xff); // unk7 (u8 on <100)
    pascal(&mut tp099, b""); // font
    pascal(&mut tp099, b""); // ruby
    tp099.extend(1u32.to_le_bytes()); // 1 glyph
    tp099.push(0x03); // Return
    tp099.push(0); // Line
    let mut p = Vec::new();
    pascal(&mut p, &tp099);
    push_str_expr(&mut p, "box");
    push_int_expr(&mut p, 1);
    push_int_expr(&mut p, 0);
    push_cmd(&mut body, 0x14, line, &p);
    line += 1;

    // 0x15 MovieStop (v103: target, time, wait — NO stop_event)
    let mut p = Vec::new();
    for _ in 0..3 {
        push_empty_expr(&mut p);
    }
    push_cmd(&mut body, 0x15, line, &p);
    line += 1;

    // 0x1D CallHist (v103: target, index, count, cut_break — NO format_name)
    let mut p = Vec::new();
    for _ in 0..4 {
        push_empty_expr(&mut p);
    }
    push_cmd(&mut body, 0x1d, line, &p);
    line += 1;

    // 0x26 GameSave (v103: slot, page, caption — NO label u32)
    let mut p = Vec::new();
    push_int_expr(&mut p, 1);
    pascal(&mut p, b"save.lsb");
    push_str_expr(&mut p, "cap");
    push_cmd(&mut body, 0x26, line, &p);
    line += 1;

    // 0x39 PropMotion (v103: 6 exprs — NO paused)
    let mut p = Vec::new();
    for _ in 0..6 {
        push_empty_expr(&mut p);
    }
    push_cmd(&mut body, 0x39, line, &p);
    line += 1;

    // 0x3A FormatHist (v103: name only — NO target)
    let mut p = Vec::new();
    push_str_expr(&mut p, "fmt");
    push_cmd(&mut body, 0x3a, line, &p);
    line += 1;

    let lsb = build_lsb(103, 64, 1, vec![0; 64], &body, line);
    let program = Program::parse(&lsb).unwrap();
    assert_eq!(program.version, 103);
    assert_eq!(program.command_count(), line as usize);
}

#[test]
fn gal_supports_gale100_gale107_16bpp_32bpp_binary_jpeg_and_same_frame_tiles() {
    // 1. Gale100 legacy fixed header (2x1 32-bpp BGRA raw)
    let mut g100 = b"Gale100".to_vec();
    g100.extend(0u32.to_le_bytes()); // name_len = 0
    g100.extend(2u32.to_le_bytes()); // width = 2
    g100.extend(1u32.to_le_bytes()); // height = 1
    g100.extend(32u32.to_le_bytes()); // bpp = 32
    g100.extend([0u8; 22]); // trailing fixed header -> offset 45
    // Frame 0
    pascal(&mut g100, b"F0");
    g100.extend(u32::MAX.to_le_bytes()); // TransColor
    g100.extend([0u8; 9]);
    g100.extend(1u32.to_le_bytes()); // layer_count = 1
    g100.extend(2u32.to_le_bytes()); // frame width
    g100.extend(1u32.to_le_bytes()); // frame height
    g100.extend(32u32.to_le_bytes()); // frame bpp = 32
    // Layer 0 (no lock byte on Gale100)
    g100.extend(0i32.to_le_bytes()); // left
    g100.extend(0i32.to_le_bytes()); // top
    g100.push(1); // visible
    g100.extend(u32::MAX.to_le_bytes()); // key
    g100.extend(255u32.to_le_bytes()); // opacity
    g100.push(0); // alpha_on = false
    pascal(&mut g100, b"L0");
    // 2 BGRA pixels: (B=10,G=20,R=30,A=128) and (B=0,G=255,R=0,A=255)
    pascal(&mut g100, &[10, 20, 30, 128, 0, 255, 0, 255]);
    pascal(&mut g100, &[]); // alpha
    assert_eq!(gal::dimensions(&g100).unwrap(), (2, 1));
    let img100 = gal::decode(&g100).unwrap();
    assert_eq!(img100.rgba, [30, 20, 10, 128, 0, 255, 0, 255]);

    // 2. Gale107 with 16-bpp (BGR;15 RGB555) and per-layer lock byte
    let mut header = Vec::new();
    header.extend(0u32.to_le_bytes()); // attrs
    header.extend(2u32.to_le_bytes()); // width
    header.extend(1u32.to_le_bytes()); // height
    header.extend(16u32.to_le_bytes()); // bpp = 16
    header.extend(1u32.to_le_bytes()); // frames = 1
    header.push(0); // frame flags
    header.push(0); // randomized
    header.push(1); // compression = Raw
    header.extend([0u8; 5]); // comp level + bg
    header.extend(0i32.to_le_bytes()); // tile w
    header.extend(0i32.to_le_bytes()); // tile h

    let mut g107 = b"Gale107".to_vec();
    pascal(&mut g107, &header);
    pascal(&mut g107, b"F0");
    g107.extend(u32::MAX.to_le_bytes());
    g107.extend([0u8; 9]);
    g107.extend(1u32.to_le_bytes()); // 1 layer
    g107.extend(2u32.to_le_bytes());
    g107.extend(1u32.to_le_bytes());
    g107.extend(16u32.to_le_bytes());
    g107.extend(0i32.to_le_bytes());
    g107.extend(0i32.to_le_bytes());
    g107.push(1);
    g107.extend(u32::MAX.to_le_bytes());
    g107.extend(255u32.to_le_bytes());
    g107.push(0);
    pascal(&mut g107, b"LockedLayer");
    g107.push(1); // Gale107 lock byte!
    // Pixel 0: pure red (r5=31 -> 0x7C00), Pixel 1: pure blue (b5=31 -> 0x001F), stride=4
    let mut px16 = Vec::new();
    px16.extend(0x7C00u16.to_le_bytes());
    px16.extend(0x001Fu16.to_le_bytes());
    pascal(&mut g107, &px16);
    pascal(&mut g107, &[]);
    let img107 = gal::decode(&g107).unwrap();
    assert_eq!(img107.rgba, [255, 0, 0, 255, 0, 0, 255, 255]);

    // 3. Binary Gale106 with CompType = 2 (JPEG)
    let jpg = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/x200-color.jpg"),
    )
    .unwrap();
    let mut jhdr = Vec::new();
    jhdr.extend(0u32.to_le_bytes());
    jhdr.extend(3u32.to_le_bytes());
    jhdr.extend(2u32.to_le_bytes());
    jhdr.extend(24u32.to_le_bytes());
    jhdr.extend(1u32.to_le_bytes());
    jhdr.push(0);
    jhdr.push(0);
    jhdr.push(2); // JPEG compression!
    jhdr.extend([0u8; 5]);
    jhdr.extend(0i32.to_le_bytes());
    jhdr.extend(0i32.to_le_bytes());
    let mut gjpg = b"Gale106".to_vec();
    pascal(&mut gjpg, &jhdr);
    pascal(&mut gjpg, b"F0");
    gjpg.extend(u32::MAX.to_le_bytes());
    gjpg.extend([0u8; 9]);
    gjpg.extend(1u32.to_le_bytes());
    gjpg.extend(3u32.to_le_bytes());
    gjpg.extend(2u32.to_le_bytes());
    gjpg.extend(24u32.to_le_bytes());
    gjpg.extend(0i32.to_le_bytes());
    gjpg.extend(0i32.to_le_bytes());
    gjpg.push(1);
    gjpg.extend(u32::MAX.to_le_bytes());
    gjpg.extend(255u32.to_le_bytes());
    gjpg.push(0);
    pascal(&mut gjpg, b"L0");
    pascal(&mut gjpg, &jpg);
    pascal(&mut gjpg, &[]);
    let decoded_jpg = gal::decode(&gjpg).unwrap();
    assert_eq!((decoded_jpg.width, decoded_jpg.height), (3, 2));

    // 4. GaleX200 with non-empty <Layer></Layer> and 32-bpp BGRA
    let xml = r#"<Frames Version="200" Width="1" Height="1" Bpp="32" Count="1" CompType="1">
      <Frame Name="F0" TransColor="-1">
        <Layers Count="1" Width="1" Height="1" Bpp="32">
          <Layer Name="L0" Visible="1" Alpha="255" AlphaOn="0"></Layer>
        </Layers>
      </Frame>
    </Frames>"#;
    let mut x200 = b"GaleX200".to_vec();
    pascal(&mut x200, &compress_to_vec_zlib(xml.as_bytes(), 3));
    pascal(&mut x200, &[5, 10, 15, 200]); // BGRA
    pascal(&mut x200, &[]);
    let decoded_x200 = gal::decode(&x200).unwrap();
    assert_eq!(decoded_x200.rgba, [15, 10, 5, 200]);
}

#[test]
fn lpm_accepts_extended_versions_and_gbk_xml() {
    let xml = "<?xml version=\"1.0\" encoding=\"GBK\"?>\
        <PrevMenu><Version>201</Version><Button>\
        <Item><Name>按钮</Name><Left>10</Left><Top>20</Top></Item>\
        </Button></PrevMenu>";
    let (encoded, _, errors) = encoding_rs::GBK.encode(xml);
    assert!(!errors);
    let buttons = menu::parse("ui/test.lpm", &encoded).unwrap();
    assert_eq!(buttons.len(), 1);
    assert_eq!(buttons[0].name, "按钮");
    assert_eq!((buttons[0].x, buttons[0].y), (10, 20));
}

#[test]
fn vm_executes_all_newly_implemented_builtins_properties_and_system_vars() {
    // Build a compiled LSB program exercising:
    // - Date/Time (0x33..0x3F)
    // - IntToStr(n, width), IntToHex(0x01), Copy(0x07) CP932 bytes, Trim(0x11) vs JTrim(0x12)
    // - HanToZen(0x55), ZenToHan(0x56), IsPathDelimiter(0x4E), IsDelimiter(0x51)
    // - Fmin(0x80), Fmax(0x81), CopyMem(0x17), SortStr(0x1F), UniqueArray(0xA4), SetArray 3D
    // - PushVar(0x9B), PopVar(0x9C)
    // - CreateObject(0xA1), SetProp(0x03) on PR_ZOOMX/PR_FLOATANGLE/PR_NAME, GetProp(0x02) PR_COMPOTYPE
    // - GetImeOpened(0xA6), SetImeOpened(0xA7), Alert(0xA8)
    // - SetCinemaProp(0xAA), GetCinemaProp(0xA9), DeleteObject(0xA2)
    // - Database: DBInsert(vals), DBInsertTable(0x76), DBCopy(0x77), DBSort(0x79), DBGetRecNo(name), DBClearRecord(0x7C)
    // - System vars: @Pi, @1Hour, @SoundON, @Week (1..=7)
    let mut body = Vec::new();
    let mut line = 0u32;
    let mut add_calc = |expr: Vec<u8>| {
        push_cmd(&mut body, 0x0e, line, &expr);
        line += 1;
    };

    // IntToStr(87, 3) -> "087", IntToHex(255, 4) -> "00FF"
    add_calc(encode_func_op(0x00, "s_pad", &[op_int(87), op_int(3)]));
    add_calc(encode_func_op(0x01, "s_hex", &[op_int(255), op_int(4)]));

    // Copy("あいう", 3, 2) -> "い" (CP932 byte index 3..5)
    add_calc(encode_func_op(
        0x07,
        "s_copy",
        &[op_str("あいう"), op_int(3), op_int(2)],
    ));
    // Trim vs JTrim on full-width space
    add_calc(encode_func_op(0x11, "s_trim", &[op_str(" \u{3000}A\u{3000} ")]));
    add_calc(encode_func_op(0x12, "s_jtrim", &[op_str(" \u{3000}A\u{3000} ")]));

    // HanToZen / ZenToHan round-trip with dakuten
    add_calc(encode_func_op(0x55, "s_zen", &[op_str("AB ｶﾞﾊﾟ")]));
    add_calc(encode_func_op(0x56, "s_han", &[op_var("s_zen")]));

    // IsPathDelimiter: '表' is CP932 0x95 0x5C (trail byte is backslash -> MUST be false at index 2!)
    // Real backslash is at byte index 3 -> MUST be true!
    add_calc(encode_func_op(
        0x4e,
        "b_trail_bs",
        &[op_str("表\\a"), op_int(2)],
    ));
    add_calc(encode_func_op(
        0x4e,
        "b_real_bs",
        &[op_str("表\\a"), op_int(3)],
    ));

    // Date/Time: 2026-12-14 (Monday) 15:30:45
    add_calc(encode_func_op(
        0x33,
        "dt",
        &[op_int(2026), op_int(12), op_int(14)],
    ));
    add_calc(encode_func_op(
        0x34,
        "tm",
        &[op_int(15), op_int(30), op_int(45)],
    ));
    add_calc(encode_func_op(
        0x35,
        "ok_dd",
        &[op_var("dt"), op_var("dy"), op_var("dm"), op_var("dd")],
    ));
    add_calc(encode_func_op(
        0x36,
        "ok_dt",
        &[op_var("tm"), op_var("th"), op_var("tmin"), op_var("ts")],
    ));
    add_calc(encode_func_op(0x3d, "wk", &[op_var("dt")]));
    add_calc(encode_func_op(0x3e, "wk_en", &[op_var("dt")]));
    add_calc(encode_func_op(0x3f, "wk_jp", &[op_var("dt")]));

    // Fmin / Fmax
    add_calc(encode_func_op(0x80, "fmin_v", &[op_int(10), op_int(3)]));
    add_calc(encode_func_op(0x81, "fmax_v", &[op_int(10), op_int(3)]));

    // PushVar / PopVar
    add_calc(encode_func_op(0x9b, "", &[op_str("stacked")]));
    add_calc(encode_func_op(0x9c, "popped_ret", &[op_var("popped_var")]));

    // SetArray 3D + GetArraySize(arr, dim) + CopyMem + SortStr + UniqueArray
    add_calc(encode_func_op(
        0x15,
        "sz3d",
        &[op_var("cube"), op_int(2), op_int(3), op_int(4)],
    ));
    add_calc(encode_func_op(0x04, "dim1", &[op_var("cube"), op_int(1)]));
    add_calc(encode_func_op(0x04, "dim2", &[op_var("cube"), op_int(2)]));
    add_calc(encode_func_op(0x17, "ok_cm", &[op_var("cube2"), op_var("cube")]));
    add_calc(encode_func_op(0x42, "", &[op_var("arr"), op_str("c")]));
    add_calc(encode_func_op(0x42, "", &[op_var("arr"), op_str("a")]));
    add_calc(encode_func_op(0x42, "", &[op_var("arr"), op_str("b")]));
    add_calc(encode_func_op(0x42, "", &[op_var("arr"), op_str("a")]));
    add_calc(encode_func_op(0x1f, "sorted_len", &[op_var("arr")]));
    add_calc(encode_func_op(0xa4, "uniq_len", &[op_var("arr")]));

    // CreateObject + SetProp (including PR_ZOOMX and PR_NAME rename) + GetProp(PR_COMPOTYPE) + DeleteObject
    add_calc(encode_func_op(
        0xa1,
        "ok_create",
        &[op_int(8), op_str("dyn_img")],
    ));
    add_calc(encode_func_op(
        0x03,
        "ok_zoom",
        &[op_str("dyn_img"), op_str("PR_ZOOMX"), op_int(150)],
    ));
    add_calc(encode_func_op(
        0x02,
        "compo_type",
        &[op_str("dyn_img"), op_str("PR_COMPOTYPE")],
    ));
    add_calc(encode_func_op(
        0x03,
        "ok_ren",
        &[op_str("dyn_img"), op_str("PR_NAME"), op_str("dyn_img2")],
    ));
    add_calc(encode_func_op(
        0x02,
        "zoom_after_ren",
        &[op_str("dyn_img2"), op_str("PR_ZOOMX")],
    ));
    add_calc(encode_func_op(0xa2, "ok_del", &[op_str("dyn_img2")]));

    // IME / Alert / CinemaProp
    add_calc(encode_func_op(
        0xa7,
        "ok_ime",
        &[op_str("edit1"), op_flag(true)],
    ));
    add_calc(encode_func_op(0xa6, "ime_state", &[op_str("edit1")]));
    add_calc(encode_func_op(0xa8, "ok_alert", &[op_str("hello alert")]));
    add_calc(encode_func_op(
        0xaa,
        "ok_cin",
        &[op_str("cin1"), op_str("clipA"), op_str("PR_ALPHA"), op_int(128)],
    ));
    add_calc(encode_func_op(
        0xa9,
        "cin_alpha",
        &[op_str("cin1"), op_str("clipA"), op_str("PR_ALPHA")],
    ));

    // Database: DBInsert(values), DBSort(0x79), DBCopy(0x77), DBInsertTable(0x76), DBGetRecNo(table), DBClearRecord(0x7C)
    add_calc(encode_func_op(0x57, "", &[op_str("t1"), op_flag(false)]));
    add_calc(encode_func_op(0x59, "", &[op_str("id"), op_int(1)]));
    add_calc(encode_func_op(0x59, "", &[op_str("label"), op_int(4), op_int(32)]));
    add_calc(encode_func_op(0x5b, "", &[op_int(30), op_str("thirty")]));
    add_calc(encode_func_op(0x5b, "", &[op_int(10), op_str("ten")]));
    add_calc(encode_func_op(0x5b, "", &[op_int(20), op_str("twenty")]));
    add_calc(encode_func_op(0x79, "ok_sort", &[op_str("id")]));
    add_calc(encode_func_op(0x5d, "first_id", &[op_str("id")]));
    // Create t2 and copy active record (id=10) into t2
    add_calc(encode_func_op(0x57, "", &[op_str("t2"), op_flag(false)]));
    add_calc(encode_func_op(0x59, "", &[op_str("id"), op_int(1)]));
    add_calc(encode_func_op(0x59, "", &[op_str("label"), op_int(4), op_int(32)]));
    add_calc(encode_func_op(0x58, "", &[op_str("t1")]));
    add_calc(encode_func_op(0x77, "ok_dbcopy", &[op_str("t2")]));
    add_calc(encode_func_op(0x65, "t2_cnt1", &[op_str("t2")]));
    // Switch to t2 and DBInsertTable from t1 where id == 30
    add_calc(encode_func_op(0x58, "", &[op_str("t2")]));
    add_calc(encode_func_op(
        0x76,
        "ok_dbins",
        &[op_str("t1"), op_str("id"), op_int(30)],
    ));
    add_calc(encode_func_op(0x65, "t2_cnt2", &[op_str("t2")]));
    add_calc(encode_func_op(0x7b, "t2_rec", &[op_str("t2")]));
    add_calc(encode_func_op(0x7c, "ok_clr", &[op_str("t2")]));
    add_calc(encode_func_op(0x65, "t2_cnt3", &[op_str("t2")]));

    // Write summary string into a message box using TpWord105 + conditional negation <!other>
    let mut tp = b"TpWord105".to_vec();
    tp.extend(0u32.to_le_bytes()); // decorators
    tp.extend(2u32.to_le_bytes()); // 2 conditions: idx 0 empty, idx 1 = "!other\nskip"
    tp.extend(0u32.to_le_bytes());
    pascal(&mut tp, b"");
    tp.extend(0u32.to_le_bytes());
    pascal(&mut tp, b"!other\nskip");
    tp.extend(0u32.to_le_bytes()); // links
    // Emit variables in order via glyph 0x07
    let vars = [
        "s_pad", "s_hex", "s_copy", "s_trim", "s_jtrim", "s_zen", "s_han",
        "b_trail_bs", "b_real_bs", "dy", "dm", "dd", "th", "tmin", "ts",
        "wk", "wk_en", "wk_jp", "fmin_v", "fmax_v", "popped_var",
        "sz3d", "dim1", "dim2", "uniq_len", "compo_type", "zoom_after_ren",
        "ok_del", "ime_state", "cin_alpha", "first_id", "t2_cnt1", "t2_cnt2", "t2_cnt3",
        "@SoundON",
    ];
    tp.extend(((vars.len() * 2) as u32).to_le_bytes());
    for (idx, var) in vars.iter().enumerate() {
        // Variable glyph with condition 1 ("!other\nskip") -> matches "box"!
        tp.push(0x07);
        tp.extend(1i32.to_le_bytes()); // condition 1
        tp.extend(0u32.to_le_bytes()); // decorator
        tp.extend(0u32.to_le_bytes()); // unk3
        tp.extend(0u32.to_le_bytes()); // link
        pascal(&mut tp, var.as_bytes());
        // Separator '|'
        tp.push(0x01);
        tp.extend(0i32.to_le_bytes());
        tp.extend(0u32.to_le_bytes());
        tp.extend(0u32.to_le_bytes());
        tp.extend((if idx + 1 == vars.len() { b'!' } else { b'|' } as u16).to_le_bytes());
        tp.extend(0u32.to_le_bytes());
    }
    let mut text_payload = Vec::new();
    pascal(&mut text_payload, &tp);
    push_str_expr(&mut text_payload, "box");
    push_int_expr(&mut text_payload, 1);
    push_int_expr(&mut text_payload, 1);
    push_int_expr(&mut text_payload, 1);
    push_cmd(&mut body, 0x14, line, &text_payload);
    line += 1;

    push_cmd(&mut body, 0x2d, line, &[]);
    line += 1;

    let lsb = build_lsb(117, 64, 1, vec![0; 64], &body, line);
    let mut vm = Vm::new("start.lsb").unwrap();
    vm.insert_script("start.lsb", &lsb).unwrap();
    let scene = vm.advance(None).unwrap();
    let expected = [
        "087",
        "00FF",
        "い",
        "\u{3000}A\u{3000}",
        "A",
        "ＡＢ\u{3000}ガパ",
        "AB ｶﾞﾊﾟ",
        "0",
        "1",
        "2026",
        "12",
        "14",
        "15",
        "30",
        "45",
        "2",
        "Monday",
        "月",
        "3",
        "10",
        "stacked",
        "24",
        "3",
        "4",
        "3",
        "8",
        "150",
        "1",
        "1",
        "128",
        "10",
        "1",
        "2",
        "0",
        "1",
    ]
    .join("|")
        + "!";
    assert_eq!(scene.text, expected);
    assert!(scene.warnings.iter().any(|w| w.contains("Alert: hello alert")));
    assert!(
        !scene
            .warnings
            .iter()
            .any(|w| w.contains("unsupported expression function")),
        "unexpected unsupported function warnings: {:?}",
        scene.warnings
    );

    // Ensure snapshot round-trip preserves new MenuInput.selected & Variables.var_stack!
    let snap = vm.snapshot().unwrap();
    let json = serde_json::to_string(&snap).unwrap();
    let restored: script::VmSnapshot = serde_json::from_str(&json).unwrap();
    let mut vm2 = Vm::new("start.lsb").unwrap();
    vm2.insert_script("start.lsb", &lsb).unwrap();
    let scene2 = vm2.restore_snapshot(restored).unwrap();
    assert_eq!(scene2.text, expected);
}
