//! End-to-end scripted gameplay regression matrix covering RPG battle loops
//! (attack / skill / defend / escape / defeat), shop buy/sell, equipment, item
//! usage, database queries, native save/load/import (`inspect-save` /
//! `jump-save` / `play` CLI), and Phase 1-4 VN interactive features.

use livemaker_android::archive::Archive;
use livemaker_android::script::VmSnapshot;
use livemaker_android::{GameSession, Input};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("build/test-data")
        .join(format!("matrix-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

// ---------------------------------------------------------------------------
// Minimal LiveMaker 3 binary builders (VF102, live.lpb, LSB117, TpWord105, save.dat)
// ---------------------------------------------------------------------------

fn push_str(out: &mut Vec<u8>, text: &str) {
    let (raw, _, _) = encoding_rs::SHIFT_JIS.encode(text);
    out.extend((raw.len() as u32).to_le_bytes());
    out.extend_from_slice(&raw);
}

#[derive(Clone)]
enum OpArg {
    Var(&'static str),
    Int(i32),
    Str(&'static str),
}

fn push_operand(out: &mut Vec<u8>, arg: &OpArg) {
    match arg {
        OpArg::Var(name) => {
            out.push(0);
            push_str(out, name);
        }
        OpArg::Int(v) => {
            out.push(1);
            out.extend(v.to_le_bytes());
        }
        OpArg::Str(s) => {
            out.push(4);
            push_str(out, s);
        }
    }
}

fn expr_empty() -> Vec<u8> {
    0u32.to_le_bytes().to_vec()
}

fn expr_op(opcode: u8, dest: &str, func: Option<u8>, args: &[OpArg]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(1u32.to_le_bytes());
    out.push(opcode);
    push_str(&mut out, dest);
    out.extend((args.len() as u32).to_le_bytes());
    if opcode == 0x0b {
        out.push(func.expect("function opcode required"));
    }
    for arg in args {
        push_operand(&mut out, arg);
    }
    out
}

fn expr_int(v: i32) -> Vec<u8> {
    expr_op(1, "", None, &[OpArg::Int(v)])
}

fn expr_str(s: &'static str) -> Vec<u8> {
    expr_op(1, "", None, &[OpArg::Str(s)])
}

fn expr_assign(dest: &str, src: OpArg) -> Vec<u8> {
    expr_op(1, dest, None, &[src])
}

fn expr_bin(opcode: u8, dest: &str, left: OpArg, right: OpArg) -> Vec<u8> {
    expr_op(opcode, dest, None, &[left, right])
}

fn expr_func(func: u8, dest: &str, args: &[OpArg]) -> Vec<u8> {
    expr_op(0x0b, dest, Some(func), args)
}

/// Build a TpWord 105 payload with plain text and optional variable expansion / decorator.
fn tpword_text(chunks: &[WordChunk]) -> Vec<u8> {
    let mut out = b"TpWord105".to_vec();
    // 1 decorator (red bold with ruby) + 0 conditions + 0 links.
    out.extend(1u32.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // count
    out.extend(0x0000_00ffu32.to_le_bytes()); // BGR red
    out.extend(0xffff_ffffu32.to_le_bytes()); // shadow inherit
    out.extend(22u32.to_le_bytes()); // font size
    out.push(0x01); // bold
    out.push(0); // edge style
    out.extend(0xffff_ffffu32.to_le_bytes()); // outline inherit
    push_str(&mut out, "");
    push_str(&mut out, "ルビ");
    out.extend(0u32.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // conditions count
    out.extend(0u32.to_le_bytes()); // links count

    let mut glyphs = Vec::new();
    let mut glyph_count = 0u32;
    let push_chars = |glyphs: &mut Vec<u8>, glyph_count: &mut u32, text: &str, dec: u32| {
        for ch in text.chars() {
            let s = ch.to_string();
            let (raw, _, _) = encoding_rs::SHIFT_JIS.encode(&s);
            let code = if raw.len() == 1 {
                u16::from(raw[0])
            } else {
                u16::from_be_bytes([raw[0], raw[1]])
            };
            glyphs.push(0x01); // Char
            glyphs.extend(u32::MAX.to_le_bytes()); // condition = none
            glyphs.extend(u32::MAX.to_le_bytes()); // link = none
            glyphs.extend(0u32.to_le_bytes()); // speed = 0
            glyphs.extend(code.to_le_bytes());
            glyphs.extend(dec.to_le_bytes());
            *glyph_count += 1;
        }
    };
    for chunk in chunks {
        match chunk {
            WordChunk::Plain(text) => push_chars(&mut glyphs, &mut glyph_count, text, u32::MAX),
            WordChunk::Styled(text) => push_chars(&mut glyphs, &mut glyph_count, text, 0),
            WordChunk::Var(name) => {
                glyphs.push(0x07); // Variable
                glyphs.extend(u32::MAX.to_le_bytes()); // condition = none
                glyphs.extend(u32::MAX.to_le_bytes()); // decorator = none
                glyphs.extend(0u32.to_le_bytes()); // unknown
                glyphs.extend(u32::MAX.to_le_bytes()); // link = none
                push_str(&mut glyphs, name);
                glyph_count += 1;
            }
            WordChunk::LineBreak => {
                glyphs.push(0x03); // Break
                glyphs.extend(u32::MAX.to_le_bytes()); // condition = none
                glyphs.push(0); // Line
                glyph_count += 1;
            }
        }
    }
    out.extend(glyph_count.to_le_bytes());
    out.extend(glyphs);
    out
}

enum WordChunk {
    Plain(&'static str),
    Styled(&'static str),
    Var(&'static str),
    LineBreak,
}

struct ScriptBuilder {
    enabled: BTreeMap<usize, Vec<usize>>,
    insts: Vec<(u8, u32, Vec<u8>)>,
}

impl ScriptBuilder {
    fn new() -> Self {
        Self {
            enabled: BTreeMap::new(),
            insts: Vec::new(),
        }
    }

    fn enable(&mut self, opcode: usize, props: &[usize]) {
        let entry = self.enabled.entry(opcode).or_default();
        for &p in props {
            if !entry.contains(&p) {
                entry.push(p);
            }
        }
        entry.sort_unstable();
    }

    fn emit(&mut self, opcode: u8, indent: u32, payload: Vec<u8>) -> u32 {
        let line = self.insts.len() as u32;
        self.insts.push((opcode, indent, payload));
        line
    }

    fn declare(&mut self, indent: u32, name: &str, kind: u8, initial: Vec<u8>) {
        let mut p = Vec::new();
        push_str(&mut p, name);
        p.push(kind);
        p.extend(initial);
        p.push(1); // global scope
        self.emit(15, indent, p);
    }

    fn calc(&mut self, indent: u32, expr: Vec<u8>) {
        self.emit(14, indent, expr);
    }

    fn label(&mut self, indent: u32, name: &str) -> u32 {
        let mut p = Vec::new();
        push_str(&mut p, name);
        self.emit(3, indent, p)
    }

    fn if_stmt(&mut self, indent: u32, cond: Vec<u8>) {
        self.emit(0, indent, cond);
    }

    fn else_if(&mut self, indent: u32, cond: Vec<u8>) {
        self.emit(1, indent, cond);
    }

    fn else_stmt(&mut self, indent: u32) {
        self.emit(2, indent, Vec::new());
    }

    fn jump(&mut self, indent: u32, path: &str, line: u32, cond: Vec<u8>) {
        let mut p = Vec::new();
        push_str(&mut p, path);
        p.extend(line.to_le_bytes());
        p.extend(cond);
        self.emit(4, indent, p);
    }

    fn exit(&mut self, indent: u32) {
        self.emit(6, indent, expr_int(1));
    }

    fn wait(&mut self, indent: u32, cond: Vec<u8>, time_ms: i32, stop_event: i32) {
        let mut p = Vec::new();
        p.extend(cond);
        p.extend(expr_int(time_ms));
        p.extend(expr_int(stop_event));
        self.emit(7, indent, p);
    }

    fn component(&mut self, indent: u32, opcode: u8, props: &[(usize, Vec<u8>)]) {
        let ids: Vec<usize> = props.iter().map(|(id, _)| *id).collect();
        self.enable(opcode as usize, &ids);
        let map: BTreeMap<usize, &Vec<u8>> = props.iter().map(|(k, v)| (*k, v)).collect();
        // Payload is finalized during `build` so all enabled properties across the
        // script share one consistent property bitmask row per opcode.
        // Store tagged raw prop entries in a sentinel format decoded in `build`.
        let mut raw = Vec::new();
        raw.extend(0xDEAD_BEEFu32.to_le_bytes());
        raw.extend((map.len() as u32).to_le_bytes());
        for (k, v) in map {
            raw.extend((k as u32).to_le_bytes());
            raw.extend((v.len() as u32).to_le_bytes());
            raw.extend_from_slice(v);
        }
        self.emit(opcode, indent, raw);
    }

    fn text(&mut self, indent: u32, target: &'static str, chunks: &[WordChunk], wait: bool) {
        let body = tpword_text(chunks);
        let mut p = Vec::new();
        p.extend((body.len() as u32).to_le_bytes());
        p.extend(body);
        p.extend(expr_str(target));
        p.extend(expr_int(1)); // history
        p.extend(expr_int(i32::from(wait)));
        p.extend(expr_int(i32::from(wait)));
        self.emit(20, indent, p);
    }

    fn clear_text(&mut self, indent: u32, target: &'static str) {
        self.emit(28, indent, expr_str(target));
    }

    fn terminate(&mut self, indent: u32) {
        self.emit(45, indent, Vec::new());
    }

    fn build(self) -> Vec<u8> {
        const ROWS: usize = 64;
        const WIDTH: usize = 22; // 176 bits (covers PR_PADDING_RIGHT = 0xAD)
        let mut table = vec![0u8; ROWS * WIDTH];
        for (&opcode, props) in &self.enabled {
            for &prop in props {
                let bit = prop - 1;
                table[opcode * WIDTH + bit / 8] |= 1 << (bit % 8);
            }
        }
        let mut body = Vec::new();
        for (idx, (opcode, indent, payload)) in self.insts.iter().enumerate() {
            body.push(*opcode);
            body.extend(indent.to_le_bytes());
            body.push(0); // muted
            body.push(0); // not_update
            body.extend((idx as u32).to_le_bytes());
            if payload.len() >= 8 && &payload[..4] == &0xDEAD_BEEFu32.to_le_bytes() {
                let mut cursor = 4;
                let count = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
                cursor += 4;
                let mut map = BTreeMap::new();
                for _ in 0..count {
                    let k = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
                    cursor += 4;
                    let len = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
                    cursor += 4;
                    map.insert(k, &payload[cursor..cursor + len]);
                    cursor += len;
                }
                if let Some(row_props) = self.enabled.get(&(*opcode as usize)) {
                    for &prop in row_props {
                        if let Some(expr) = map.get(&prop) {
                            body.extend_from_slice(expr);
                        } else {
                            body.extend(expr_empty());
                        }
                    }
                }
            } else {
                body.extend_from_slice(payload);
            }
        }
        let mut out = Vec::new();
        out.extend(117u32.to_le_bytes());
        out.push(0);
        out.extend((ROWS as u32).to_le_bytes());
        out.extend((WIDTH as u32).to_le_bytes());
        out.extend(table);
        out.extend((self.insts.len() as u32).to_le_bytes());
        out.extend(body);
        out
    }
}

fn build_lpb(title: &str, entry: &str, width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(117u32.to_le_bytes());
    push_str(&mut out, title);
    out.extend(width.to_le_bytes());
    out.extend(height.to_le_bytes());
    out.extend([0u8; 8]);
    push_str(&mut out, entry);
    push_str(&mut out, ""); // exit page
    push_str(&mut out, ""); // source folder
    out.extend([0u8; 6]);
    push_str(&mut out, ".ogg");
    out.extend([0u8; 3]);
    push_str(&mut out, "");
    push_str(&mut out, "");
    out.extend(0u32.to_le_bytes()); // 0 project variables
    out
}

fn build_vf102(members: &[(&str, &[u8])]) -> Vec<u8> {
    const SEED: u32 = 0x75d6_ee39;
    let next_key = |state: &mut u32| -> u32 {
        *state = state.wrapping_mul(5).wrapping_add(SEED);
        *state
    };
    let mut out = b"vf".to_vec();
    out.extend(102u32.to_le_bytes());
    out.extend((members.len() as u32).to_le_bytes());
    let mut name_key = 0u32;
    for (name, _) in members {
        let (raw, _, _) = encoding_rs::SHIFT_JIS.encode(name);
        out.extend((raw.len() as u32).to_le_bytes());
        for &b in raw.iter() {
            out.push(b ^ (next_key(&mut name_key) as u8));
        }
    }
    let dir_size = out.len() + (members.len() + 1) * 8 + members.len() * 10;
    let mut offsets = Vec::with_capacity(members.len() + 1);
    let mut cursor = dir_size as u64;
    for (_, data) in members {
        offsets.push(cursor);
        cursor += data.len() as u64;
    }
    offsets.push(cursor);
    let mut offset_key = 0u32;
    for offset in offsets {
        let mask = next_key(&mut offset_key);
        let mask64 = i64::from(mask as i32) as u64;
        let encoded = offset ^ mask64;
        out.extend((encoded as u32).to_le_bytes());
        out.extend(((encoded >> 32) as u32).to_le_bytes());
    }
    out.extend(std::iter::repeat_n(1u8, members.len()));
    out.extend(vec![0u8; members.len() * 8]);
    out.extend(std::iter::repeat_n(0u8, members.len()));
    assert_eq!(out.len(), dir_size);
    for (_, data) in members {
        out.extend_from_slice(data);
    }
    out
}

fn build_v202_save_member(
    caption: &str,
    header_script: &str,
    frame_script: &str,
    frame_line: u32,
    ints: &[(&str, i32)],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(202u32.to_le_bytes());
    push_str(&mut out, caption);
    push_str(&mut out, header_script);
    out.extend(0u32.to_le_bytes());
    push_str(&mut out, frame_script);
    out.extend(frame_line.to_le_bytes());
    out.extend([0u8; 8]);
    out.extend((ints.len() as u32).to_le_bytes());
    for &(name, value) in ints {
        out.push(1); // integer variable
        push_str(&mut out, name);
        out.extend(0u32.to_le_bytes()); // rank 0
        out.extend(1u32.to_le_bytes()); // count 1
        out.extend(value.to_le_bytes());
        out.extend([0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x00]);
    }
    out
}

// ---------------------------------------------------------------------------
// 1. RPG Battle Matrix: Attack, Skill, Defend, Escape, Defeat
// ---------------------------------------------------------------------------

fn build_battle_game() -> Vec<u8> {
    // Battle script:
    //   HP=20, MP=6, ATK=5, EHP=12, EATK=6, GOLD=30, EXP=0, ACT=0, DONE=0
    //   Menu choices: 0=Attack, 1=Skill(3MP,10dmg), 2=Defend(half dmg), 3=Escape
    //   Callback sets ACT=@SenderIndex+1 and returns; loop resolves turn.
    let mut main = ScriptBuilder::new();
    main.declare(0, "HP", 1, expr_int(20));
    main.declare(0, "MP", 1, expr_int(6));
    main.declare(0, "ATK", 1, expr_int(5));
    main.declare(0, "EHP", 1, expr_int(12));
    main.declare(0, "EATK", 1, expr_int(6));
    main.declare(0, "GOLD", 1, expr_int(30));
    main.declare(0, "EXP", 1, expr_int(0));
    main.declare(0, "ACT", 1, expr_int(0));
    main.declare(0, "DMG", 1, expr_int(0));
    main.declare(0, "OUTCOME", 4, expr_str(""));
    main.component(
        0,
        10,
        &[
            (1, expr_str("msg")),
            (4, expr_int(20)),
            (5, expr_int(420)),
            (6, expr_int(760)),
            (7, expr_int(150)),
        ],
    );

    let loop_line = main.label(0, "turn_loop");
    main.calc(0, expr_assign("ACT", OpArg::Int(0)));
    main.component(
        0,
        25,
        &[
            (1, expr_str("cmd")),
            (0x49, expr_str("cb.lsb:0")),
            (0x33, expr_str("Attack\r\nSkill\r\nDefend\r\nEscape")),
            (0x48, expr_int(1)),
        ],
    );
    main.wait(
        0,
        expr_bin(0x0c, "", OpArg::Var("ACT"), OpArg::Int(0)),
        0,
        0,
    );

    // ACT == 1: Attack
    main.if_stmt(0, expr_bin(0x0c, "", OpArg::Var("ACT"), OpArg::Int(1)));
    main.calc(
        1,
        expr_bin(0x03, "EHP", OpArg::Var("EHP"), OpArg::Var("ATK")),
    );
    main.calc(1, expr_assign("DMG", OpArg::Var("EATK")));

    // ACT == 2: Skill (costs 3 MP, deals 10 damage; falls back to 0 damage if MP < 3)
    main.else_if(0, expr_bin(0x0c, "", OpArg::Var("ACT"), OpArg::Int(2)));
    main.if_stmt(1, expr_bin(0x0f, "", OpArg::Var("MP"), OpArg::Int(3)));
    main.calc(2, expr_bin(0x03, "MP", OpArg::Var("MP"), OpArg::Int(3)));
    main.calc(2, expr_bin(0x03, "EHP", OpArg::Var("EHP"), OpArg::Int(10)));
    main.calc(1, expr_assign("DMG", OpArg::Var("EATK")));

    // ACT == 3: Defend (half incoming enemy damage)
    main.else_if(0, expr_bin(0x0c, "", OpArg::Var("ACT"), OpArg::Int(3)));
    main.calc(1, expr_bin(0x05, "DMG", OpArg::Var("EATK"), OpArg::Int(2)));

    // ACT == 4: Escape
    main.else_stmt(0);
    main.calc(1, expr_assign("OUTCOME", OpArg::Str("ESCAPED")));
    main.clear_text(1, "msg");
    main.text(
        1,
        "msg",
        &[
            WordChunk::Plain("Escaped! HP="),
            WordChunk::Var("HP"),
            WordChunk::Plain(" GOLD="),
            WordChunk::Var("GOLD"),
        ],
        true,
    );
    main.terminate(1);

    // Check enemy defeat
    main.if_stmt(0, expr_bin(0x10, "", OpArg::Var("EHP"), OpArg::Int(0)));
    main.calc(1, expr_bin(0x02, "GOLD", OpArg::Var("GOLD"), OpArg::Int(50)));
    main.calc(1, expr_bin(0x02, "EXP", OpArg::Var("EXP"), OpArg::Int(15)));
    main.calc(1, expr_assign("OUTCOME", OpArg::Str("VICTORY")));
    main.clear_text(1, "msg");
    main.text(
        1,
        "msg",
        &[
            WordChunk::Plain("Victory! HP="),
            WordChunk::Var("HP"),
            WordChunk::Plain(" MP="),
            WordChunk::Var("MP"),
            WordChunk::Plain(" GOLD="),
            WordChunk::Var("GOLD"),
            WordChunk::Plain(" EXP="),
            WordChunk::Var("EXP"),
        ],
        true,
    );
    main.terminate(1);

    // Enemy counterattack
    main.calc(0, expr_bin(0x03, "HP", OpArg::Var("HP"), OpArg::Var("DMG")));
    main.if_stmt(0, expr_bin(0x10, "", OpArg::Var("HP"), OpArg::Int(0)));
    main.calc(1, expr_assign("OUTCOME", OpArg::Str("DEFEAT")));
    main.clear_text(1, "msg");
    main.text(
        1,
        "msg",
        &[WordChunk::Plain("Defeated! HP="), WordChunk::Var("HP")],
        true,
    );
    main.terminate(1);

    // Status update and next turn
    main.clear_text(0, "msg");
    main.text(
        0,
        "msg",
        &[
            WordChunk::Plain("Turn HP="),
            WordChunk::Var("HP"),
            WordChunk::Plain(" MP="),
            WordChunk::Var("MP"),
            WordChunk::Plain(" EHP="),
            WordChunk::Var("EHP"),
        ],
        true,
    );
    main.jump(0, "", loop_line, expr_int(1));

    // Menu OnSelect callback: LiveMaker sets @SelIndex to the 0-based choice index.
    let mut cb = ScriptBuilder::new();
    cb.calc(0, expr_bin(0x02, "ACT", OpArg::Var("@SelIndex"), OpArg::Int(1)));
    cb.exit(0);

    let lpb = build_lpb("RPG Battle Matrix", "battle.lsb", 800, 600);
    let main_lsb = main.build();
    let cb_lsb = cb.build();
    build_vf102(&[
        ("live.lpb", &lpb),
        ("battle.lsb", &main_lsb),
        ("cb.lsb", &cb_lsb),
    ])
}

#[test]
fn rpg_battle_matrix_covers_attack_skill_defend_escape_and_defeat() {
    let dir = temp_dir("battle");
    let dat = dir.join("game.dat");
    std::fs::write(&dat, build_battle_game()).unwrap();

    // 1. Skill (10 dmg, 3 MP) -> enemy counterattacks (HP 20->14, EHP 12->2) -> Attack (5 dmg) -> Victory!
    {
        let mut arc = Archive::open(&dat).unwrap();
        let mut session = GameSession::open(&mut arc).unwrap();
        assert_eq!(session.scene().choices, ["Attack", "Skill", "Defend", "Escape"]);

        // Turn 1: Skill
        let s1 = session.step(&Input::Button(1)).unwrap();
        assert!(s1.text.contains("Turn HP=14 MP=3 EHP=2"), "got: {}", s1.text);

        // Advance past turn summary -> back to battle menu
        let menu2 = session.step(&Input::Button(-1)).unwrap();
        assert_eq!(menu2.choices.len(), 4);

        // Turn 2: Attack -> Victory (GOLD 30->80, EXP 0->15)
        let win = session.step(&Input::Button(0)).unwrap();
        assert!(
            win.text.contains("Victory! HP=14 MP=3 GOLD=80 EXP=15"),
            "got: {}",
            win.text
        );
        assert!(session.step(&Input::Button(-1)).unwrap().finished);
    }

    // 2. Defend (halves enemy damage: 6/2 = 3, HP 20->17) -> Escape (GOLD stays 30).
    {
        let mut arc = Archive::open(&dat).unwrap();
        let mut session = GameSession::open(&mut arc).unwrap();
        let s1 = session.step(&Input::Button(2)).unwrap();
        assert!(s1.text.contains("Turn HP=17 MP=6 EHP=12"), "got: {}", s1.text);
        session.step(&Input::Button(-1)).unwrap();
        let esc = session.step(&Input::Button(3)).unwrap();
        assert!(esc.text.contains("Escaped! HP=17 GOLD=30"), "got: {}", esc.text);
        assert!(session.step(&Input::Button(-1)).unwrap().finished);
    }

    // 3. Defeat: import low-HP save (HP=5) via native save slot and pick Defend/Attack until HP <= 0.
    {
        let save_member = build_v202_save_member(
            "LowHP",
            "battle.lsb",
            "battle.lsb",
            0,
            &[("HP", 5), ("MP", 0), ("ATK", 1), ("EHP", 20), ("EATK", 6)],
        );
        let save_path = dir.join("save.dat");
        std::fs::write(&save_path, build_vf102(&[("GAMESAVEDATA1", &save_member)])).unwrap();
        let mut saves = livemaker_android::save::SaveArchive::open(&save_path).unwrap();
        let slot = saves.read_slot(1).unwrap();
        let mut arc = Archive::open(&dat).unwrap();
        let mut session = GameSession::open(&mut arc).unwrap();
        // Jump straight to turn_loop after variables are imported.
        let declared = session.declared_variable_kinds();
        let state = livemaker_android::save_state_with_kinds(&slot, &declared);
        // Line 11 is label "turn_loop" (after 10 Declares + 1 MessageBox).
        session.jump_with_state(None, "battle.lsb:11", &state).unwrap();
        let defeat = session.step(&Input::Button(0)).unwrap();
        assert!(defeat.text.contains("Defeated! HP=-1"), "got: {}", defeat.text);
        assert!(session.step(&Input::Button(-1)).unwrap().finished);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 2. Shop, Equipment, Item Usage, Database, and CLI jump-save/play Matrix
// ---------------------------------------------------------------------------

fn build_town_rpg_game() -> Vec<u8> {
    // Database TSV: ID, Name, Price, Power
    let items_tsv = b"ID\tName\tPrice\tPower\r\n1\tHerb\t20\t5\r\n2\tIronSword\t100\t7\r\n";

    // Entry script initializes defaults and jumps to shop.lsb
    let mut init = ScriptBuilder::new();
    init.declare(0, "GOLD", 1, expr_int(30));
    init.declare(0, "HP", 1, expr_int(6));
    init.declare(0, "MAXHP", 1, expr_int(10));
    init.declare(0, "ATK", 1, expr_int(5));
    init.declare(0, "HERB", 1, expr_int(0));
    init.declare(0, "SWORD", 1, expr_int(0));
    init.declare(0, "EQUIPPED", 1, expr_int(0));
    init.declare(0, "ACT", 1, expr_int(0));
    init.declare(0, "PRICE", 1, expr_int(0));
    init.declare(0, "INAME", 4, expr_str(""));
    init.jump(0, "shop.lsb", 0, expr_int(1));

    // Town / Shop / Equip / Item hub script
    let mut shop = ScriptBuilder::new();
    // Ensure DB is loaded
    shop.calc(0, expr_func(0x57, "", &[OpArg::Str("DBItem"), OpArg::Int(0)]));
    shop.calc(0, expr_func(0x6b, "", &[OpArg::Str("items.tsv")]));
    shop.component(
        0,
        10,
        &[
            (1, expr_str("msg")),
            (4, expr_int(20)),
            (5, expr_int(420)),
            (6, expr_int(760)),
            (7, expr_int(150)),
        ],
    );

    let hub = shop.label(0, "hub");
    shop.calc(0, expr_assign("ACT", OpArg::Int(0)));
    shop.component(
        0,
        25,
        &[
            (1, expr_str("town_menu")),
            (0x49, expr_str("town_cb.lsb:0")),
            (
                0x33,
                expr_str("Buy Herb\r\nBuy Sword\r\nSell Herb\r\nEquip Sword\r\nUse Herb\r\nLeave"),
            ),
            (0x48, expr_int(1)),
        ],
    );
    shop.wait(
        0,
        expr_bin(0x0c, "", OpArg::Var("ACT"), OpArg::Int(0)),
        0,
        0,
    );

    // 1: Buy Herb (price looked up from DBItem!)
    shop.if_stmt(0, expr_bin(0x0c, "", OpArg::Var("ACT"), OpArg::Int(1)));
    shop.calc(
        1,
        expr_func(
            0x6c,
            "PRICE",
            &[
                OpArg::Str("DBItem"),
                OpArg::Str("ID"),
                OpArg::Str("1"),
                OpArg::Int(0),
                OpArg::Int(0),
                OpArg::Str("Price"),
                OpArg::Int(999),
            ],
        ),
    );
    shop.calc(
        1,
        expr_func(
            0x72,
            "INAME",
            &[
                OpArg::Str("DBItem"),
                OpArg::Str("ID"),
                OpArg::Str("1"),
                OpArg::Int(0),
                OpArg::Int(0),
                OpArg::Str("Name"),
                OpArg::Str("?"),
            ],
        ),
    );
    shop.if_stmt(1, expr_bin(0x0f, "", OpArg::Var("GOLD"), OpArg::Var("PRICE")));
    shop.calc(2, expr_bin(0x03, "GOLD", OpArg::Var("GOLD"), OpArg::Var("PRICE")));
    shop.calc(2, expr_bin(0x02, "HERB", OpArg::Var("HERB"), OpArg::Int(1)));
    shop.clear_text(2, "msg");
    shop.text(
        2,
        "msg",
        &[
            WordChunk::Plain("Bought "),
            WordChunk::Var("INAME"),
            WordChunk::Plain(" GOLD="),
            WordChunk::Var("GOLD"),
            WordChunk::Plain(" HERB="),
            WordChunk::Var("HERB"),
        ],
        true,
    );
    shop.else_stmt(1);
    shop.clear_text(2, "msg");
    shop.text(2, "msg", &[WordChunk::Plain("Not enough gold")], true);

    // 2: Buy Sword (100G)
    shop.else_if(0, expr_bin(0x0c, "", OpArg::Var("ACT"), OpArg::Int(2)));
    shop.calc(
        1,
        expr_func(
            0x6c,
            "PRICE",
            &[
                OpArg::Str("DBItem"),
                OpArg::Str("ID"),
                OpArg::Str("2"),
                OpArg::Int(0),
                OpArg::Int(0),
                OpArg::Str("Price"),
                OpArg::Int(999),
            ],
        ),
    );
    shop.if_stmt(1, expr_bin(0x0f, "", OpArg::Var("GOLD"), OpArg::Var("PRICE")));
    shop.calc(2, expr_bin(0x03, "GOLD", OpArg::Var("GOLD"), OpArg::Var("PRICE")));
    shop.calc(2, expr_bin(0x02, "SWORD", OpArg::Var("SWORD"), OpArg::Int(1)));
    shop.clear_text(2, "msg");
    shop.text(
        2,
        "msg",
        &[
            WordChunk::Plain("Bought IronSword GOLD="),
            WordChunk::Var("GOLD"),
            WordChunk::Plain(" SWORD="),
            WordChunk::Var("SWORD"),
        ],
        true,
    );
    shop.else_stmt(1);
    shop.clear_text(2, "msg");
    shop.text(2, "msg", &[WordChunk::Plain("Not enough gold for sword")], true);

    // 3: Sell Herb (+10G)
    shop.else_if(0, expr_bin(0x0c, "", OpArg::Var("ACT"), OpArg::Int(3)));
    shop.if_stmt(1, expr_bin(0x0d, "", OpArg::Var("HERB"), OpArg::Int(0)));
    shop.calc(2, expr_bin(0x03, "HERB", OpArg::Var("HERB"), OpArg::Int(1)));
    shop.calc(2, expr_bin(0x02, "GOLD", OpArg::Var("GOLD"), OpArg::Int(10)));
    shop.clear_text(2, "msg");
    shop.text(
        2,
        "msg",
        &[
            WordChunk::Plain("Sold Herb GOLD="),
            WordChunk::Var("GOLD"),
            WordChunk::Plain(" HERB="),
            WordChunk::Var("HERB"),
        ],
        true,
    );
    shop.else_stmt(1);
    shop.clear_text(2, "msg");
    shop.text(2, "msg", &[WordChunk::Plain("No herb to sell")], true);

    // 4: Equip Sword (+7 ATK)
    shop.else_if(0, expr_bin(0x0c, "", OpArg::Var("ACT"), OpArg::Int(4)));
    shop.if_stmt(1, expr_bin(0x0d, "", OpArg::Var("SWORD"), OpArg::Int(0)));
    shop.if_stmt(2, expr_bin(0x0c, "", OpArg::Var("EQUIPPED"), OpArg::Int(0)));
    shop.calc(3, expr_assign("EQUIPPED", OpArg::Int(1)));
    shop.calc(3, expr_bin(0x02, "ATK", OpArg::Var("ATK"), OpArg::Int(7)));
    shop.clear_text(2, "msg");
    shop.text(
        2,
        "msg",
        &[WordChunk::Plain("Equipped Sword ATK="), WordChunk::Var("ATK")],
        true,
    );
    shop.else_stmt(1);
    shop.clear_text(2, "msg");
    shop.text(2, "msg", &[WordChunk::Plain("No sword owned")], true);

    // 5: Use Herb (+5 HP capped at MAXHP)
    shop.else_if(0, expr_bin(0x0c, "", OpArg::Var("ACT"), OpArg::Int(5)));
    shop.if_stmt(1, expr_bin(0x0d, "", OpArg::Var("HERB"), OpArg::Int(0)));
    shop.calc(2, expr_bin(0x03, "HERB", OpArg::Var("HERB"), OpArg::Int(1)));
    shop.calc(2, expr_bin(0x02, "HP", OpArg::Var("HP"), OpArg::Int(5)));
    shop.if_stmt(2, expr_bin(0x0d, "", OpArg::Var("HP"), OpArg::Var("MAXHP")));
    shop.calc(3, expr_assign("HP", OpArg::Var("MAXHP")));
    shop.clear_text(2, "msg");
    shop.text(
        2,
        "msg",
        &[
            WordChunk::Plain("Used Herb HP="),
            WordChunk::Var("HP"),
            WordChunk::Plain(" HERB="),
            WordChunk::Var("HERB"),
        ],
        true,
    );
    shop.else_stmt(1);
    shop.clear_text(2, "msg");
    shop.text(2, "msg", &[WordChunk::Plain("No herb left")], true);

    // 6: Leave
    shop.else_stmt(0);
    shop.terminate(1);

    shop.jump(0, "", hub, expr_int(1));

    let mut cb = ScriptBuilder::new();
    cb.calc(0, expr_bin(0x02, "ACT", OpArg::Var("@SelIndex"), OpArg::Int(1)));
    cb.exit(0);

    let lpb = build_lpb("RPG Town Matrix", "init.lsb", 800, 600);
    let init_lsb = init.build();
    let shop_lsb = shop.build();
    let cb_lsb = cb.build();
    build_vf102(&[
        ("live.lpb", &lpb),
        ("init.lsb", &init_lsb),
        ("shop.lsb", &shop_lsb),
        ("town_cb.lsb", &cb_lsb),
        ("items.tsv", items_tsv),
    ])
}

#[test]
fn rpg_shop_equipment_and_item_usage_matrix() {
    let dir = temp_dir("town");
    let dat = dir.join("game.dat");
    std::fs::write(&dat, build_town_rpg_game()).unwrap();

    let mut arc = Archive::open(&dat).unwrap();
    let mut session = GameSession::open(&mut arc).unwrap();
    assert_eq!(session.scene().choices.len(), 6);

    // Insufficient gold guard: GOLD=30, Sword costs 100G.
    let s = session.step(&Input::Button(1)).unwrap();
    assert!(s.text.contains("Not enough gold for sword"), "got: {}", s.text);
    session.step(&Input::Button(-1)).unwrap();

    // Buy Herb (30 -> 10G, HERB 0 -> 1) via DBDirectGetInt/Str lookup.
    let s = session.step(&Input::Button(0)).unwrap();
    assert!(s.text.contains("Bought Herb GOLD=10 HERB=1"), "got: {}", s.text);
    session.step(&Input::Button(-1)).unwrap();

    // Use Herb (HP 6 + 5 -> capped at MAXHP 10, HERB 1 -> 0).
    let s = session.step(&Input::Button(4)).unwrap();
    assert!(s.text.contains("Used Herb HP=10 HERB=0"), "got: {}", s.text);
    session.step(&Input::Button(-1)).unwrap();

    // Sell Herb when empty -> rejected cleanly.
    let s = session.step(&Input::Button(2)).unwrap();
    assert!(s.text.contains("No herb to sell"), "got: {}", s.text);
    session.step(&Input::Button(-1)).unwrap();

    // Leave finishes cleanly.
    assert!(session.step(&Input::Button(5)).unwrap().finished);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_jump_save_and_play_matrix_drives_midgame_shop_and_demo_routes() {
    let bin = env!("CARGO_BIN_EXE_livemaker-runtime");
    let dir = temp_dir("cli");
    let dat = dir.join("game.dat");
    std::fs::write(&dat, build_town_rpg_game()).unwrap();

    // Build a mid-game native save slot (GOLD=2482, HP=6, MAXHP=10, ATK=5, HERB=1, SWORD=0).
    let member = build_v202_save_member(
        "49. Town Shop LV11",
        "save_menu.lsb",
        "shop.lsb",
        0,
        &[
            ("GOLD", 2482),
            ("HP", 6),
            ("MAXHP", 10),
            ("ATK", 5),
            ("HERB", 1),
            ("SWORD", 0),
            ("EQUIPPED", 0),
        ],
    );
    let save_dat = dir.join("save.dat");
    std::fs::write(&save_dat, build_vf102(&[("GAMESAVEDATA49", &member)])).unwrap();

    // 1. CLI `inspect-save` lists slot 49 and decodes its variables.
    let list_out = ProcessCommand::new(bin)
        .args(["inspect-save", save_dat.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(list_out.status.success(), "{:?}", String::from_utf8_lossy(&list_out.stderr));
    let list_json: serde_json::Value =
        serde_json::from_slice(&list_out.stdout).expect("valid inspect-save line");
    assert_eq!(list_json["slot"], 49);
    assert_eq!(list_json["caption"], "49. Town Shop LV11");

    // 2. CLI `jump-save` buys Herb (2482->2462), buys Sword (2462->2362), equips Sword (ATK=12), sells Herb (2362->2372).
    let jump_out = ProcessCommand::new(bin)
        .args([
            "jump-save",
            dat.to_str().unwrap(),
            save_dat.to_str().unwrap(),
            "49",
            "0", // Buy Herb: GOLD 2482 -> 2462, HERB 1 -> 2
            "next",
            "1", // Buy Sword: GOLD 2462 -> 2362, SWORD 0 -> 1
            "next",
            "3", // Equip Sword: ATK 5 -> 12
            "next",
            "2", // Sell Herb: GOLD 2362 -> 2372, HERB 2 -> 1
        ])
        .output()
        .unwrap();
    assert!(
        jump_out.status.success(),
        "jump-save stderr: {}",
        String::from_utf8_lossy(&jump_out.stderr)
    );
    let scene: serde_json::Value = serde_json::from_slice(&jump_out.stdout).unwrap();
    assert!(
        scene["text"]
            .as_str()
            .unwrap()
            .contains("Sold Herb GOLD=2372 HERB=1"),
        "unexpected scene text: {}",
        scene["text"]
    );

    // 3. CLI `play` drives bundled demo/game.dat interactively over stdin/stdout for BOTH endings.
    let demo = Path::new(env!("CARGO_MANIFEST_DIR")).join("demo/game.dat");
    for (choice, expected_phrase) in [(0, "lantern on the steps"), (1, "hear the ferry")] {
        let mut child = ProcessCommand::new(bin)
            .args(["play", demo.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let stdin = child.stdin.as_mut().unwrap();
            writeln!(stdin, "-1").unwrap();
            writeln!(stdin, "{choice}").unwrap();
            writeln!(stdin, "-1").unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "play stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<serde_json::Value> = stdout
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 4, "opening -> menu -> ending -> finished");
        assert!(lines[2]["text"].as_str().unwrap().contains(expected_phrase));
        assert_eq!(lines[3]["finished"], true);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 3. Native Save/Load, SaveScreen, CopyFile, and Phase 1-4 Feature Matrix
// ---------------------------------------------------------------------------

#[test]
fn phase1_to_phase4_interactive_vn_and_save_feature_matrix() {
    let dir = temp_dir("phase14");
    let dat = dir.join("game.dat");

    // Create a minimal valid 2x2 Gale105 image for MapImg / Wave tests.
    let mut gal = b"Gale105".to_vec();
    let mut hdr = Vec::new();
    for w in [0u32, 2, 2, 24, 1] {
        hdr.extend(w.to_le_bytes());
    }
    hdr.extend([0, 0, 1, 0]);
    for w in [0u32, 0, 0] {
        hdr.extend(w.to_le_bytes());
    }
    gal.extend((hdr.len() as u32).to_le_bytes());
    gal.extend(hdr);
    gal.extend(5u32.to_le_bytes());
    gal.extend(b"Frame");
    gal.extend(u32::MAX.to_le_bytes());
    gal.extend([0u8; 9]);
    for w in [1u32, 2, 2, 24] {
        gal.extend(w.to_le_bytes());
    }
    for w in [0u32, 0] {
        gal.extend(w.to_le_bytes());
    }
    gal.push(1);
    for w in [u32::MAX, 255] {
        gal.extend(w.to_le_bytes());
    }
    gal.push(0);
    gal.extend(5u32.to_le_bytes());
    gal.extend(b"Layer");
    let raw_pixels = [10u8, 20, 30, 40, 50, 60, 0, 0, 70, 80, 90, 100, 110, 120, 0, 0];
    gal.extend((raw_pixels.len() as u32).to_le_bytes());
    gal.extend(raw_pixels);
    gal.extend(0u32.to_le_bytes());

    let mut main = ScriptBuilder::new();
    main.declare(0, "VOL", 1, expr_int(50));
    main.declare(0, "SLOTS_NO", 1, expr_int(0));
    main.declare(0, "SLOTS_CAP", 4, expr_str(""));
    main.declare(0, "SLOT_COUNT", 1, expr_int(0));

    // Message box + Slider + Movie + Particle + Fire + MapImg + Wave
    main.component(
        0,
        10,
        &[
            (1, expr_str("msg")),
            (4, expr_int(20)),
            (5, expr_int(420)),
            (6, expr_int(760)),
            (7, expr_int(150)),
        ],
    );
    main.component(
        0,
        51, // Slider
        &[
            (1, expr_str("bgm_slider")),
            (4, expr_int(40)),
            (5, expr_int(40)),
            (6, expr_int(200)),
            (7, expr_int(24)),
            (0x7c, expr_int(0)),   // MIN
            (0x7d, expr_int(100)), // MAX
            (0x7e, expr_int(50)),  // VALUE
            (0x22, expr_str("slider_cb.lsb:0")),
        ],
    );
    main.component(
        0,
        12, // Movie (0x0C)
        &[
            (1, expr_str("intro_mv")),
            (3, expr_str("movie/intro.wmv")),
            (4, expr_int(80)),
            (5, expr_int(60)),
            (6, expr_int(640)),
            (7, expr_int(360)),
            (0x1e, expr_int(1)), // looping
        ],
    );
    main.component(
        0,
        36, // ParticleNew (0x24)
        &[
            (1, expr_str("petals")),
            (6, expr_int(800)),
            (7, expr_int(600)),
            (0x2e, expr_int(32)),
        ],
    );
    main.component(
        0,
        37, // FireNew (0x25)
        &[
            (1, expr_str("flame")),
            (4, expr_int(600)),
            (5, expr_int(300)),
            (6, expr_int(80)),
            (7, expr_int(120)),
        ],
    );
    main.component(
        0,
        48, // MapImgNew (0x30)
        &[
            (1, expr_str("world_map")),
            (3, expr_str("art/tile.gal")),
            (4, expr_int(12)),
            (5, expr_int(12)),
        ],
    );
    main.component(
        0,
        49, // WaveNew (0x31)
        &[
            (1, expr_str("sea")),
            (3, expr_str("art/tile.gal")),
            (4, expr_int(0)),
            (5, expr_int(200)),
            (0x6c, expr_int(10)), // AMP
            (0x6d, expr_int(40)), // WAVELEN
        ],
    );

    // Rich TpWord dialogue (styled + Ruby) followed by a settings Wait loop
    // that stays open while VOL == 50 until the player drags the slider.
    main.text(
        0,
        "msg",
        &[
            WordChunk::Styled("Hero"),
            WordChunk::Plain(" VOL="),
            WordChunk::Var("VOL"),
            WordChunk::LineBreak,
        ],
        false,
    );
    main.wait(
        0,
        expr_bin(0x0c, "", OpArg::Var("VOL"), OpArg::Int(50)),
        0,
        1,
    );

    // SaveScreen + CopyFile + GameSave (0x26) with resume point + ListSaveCaption (0x86) + CallHist (0x1D)
    main.calc(
        0,
        expr_func(
            0x89,
            "",
            &[
                OpArg::Str("mem:__savescr.gal"),
                OpArg::Int(160),
                OpArg::Int(120),
                OpArg::Int(0),
            ],
        ),
    );
    main.calc(
        0,
        expr_func(
            0x9e,
            "",
            &[
                OpArg::Str("mem:__savescr.gal"),
                OpArg::Str("save:__savescr1.gal"),
            ],
        ),
    );
    let mut gs = Vec::new();
    gs.extend(expr_int(1));
    push_str(&mut gs, "main.lsb");
    gs.extend(0u32.to_le_bytes());
    gs.extend(expr_str("1. Phase4"));
    main.emit(38, 0, gs); // GameSave
    main.calc(
        0,
        expr_func(
            0x86,
            "SLOT_COUNT",
            &[OpArg::Var("SLOTS_NO"), OpArg::Var("SLOTS_CAP")],
        ),
    );
    // CallHist with empty target -> triggers host backlog_request
    let mut ch = Vec::new();
    ch.extend(expr_str(""));
    ch.extend(expr_int(0));
    ch.extend(expr_int(10));
    ch.extend(expr_int(0));
    ch.extend(expr_str(""));
    main.emit(29, 0, ch);
    main.text(
        0,
        "msg",
        &[WordChunk::Plain("Saved VOL="), WordChunk::Var("VOL")],
        true,
    );
    // Stop movie & finish
    let mut ms = Vec::new();
    ms.extend(expr_str("intro_mv"));
    ms.extend(expr_int(0));
    ms.extend(expr_int(0));
    ms.extend(expr_int(0));
    main.emit(21, 0, ms);
    main.terminate(0);

    // Slider callback reads VALUE into VOL
    let mut scb = ScriptBuilder::new();
    let mut gp = Vec::new();
    gp.extend(expr_str("bgm_slider"));
    gp.extend(expr_int(0x7d)); // 0-based 0x7d -> 1-based 0x7e = PR_VALUE
    push_str(&mut gp, "VOL");
    scb.emit(17, 0, gp);
    scb.exit(0);

    let lpb = build_lpb("Phase 1-4 Matrix", "main.lsb", 800, 600);
    let main_lsb = main.build();
    let scb_lsb = scb.build();
    let vf = build_vf102(&[
        ("live.lpb", &lpb),
        ("main.lsb", &main_lsb),
        ("slider_cb.lsb", &scb_lsb),
        ("art/tile.gal", &gal),
        ("movie/intro.wmv", b"fake-wmv-bytes"),
    ]);
    std::fs::write(&dat, vf).unwrap();

    let mut arc = Archive::open(&dat).unwrap();
    let session = GameSession::open(&mut arc).unwrap();
    let s0 = session.scene();
    assert!(s0.warnings.is_empty(), "unexpected warnings: {:?}", s0.warnings);
    assert_eq!(s0.sliders.len(), 1);
    assert_eq!(s0.sliders[0].value, 50);
    assert_eq!(s0.movies.len(), 1);
    assert_eq!(s0.movies[0].source, "movie/intro.wmv");
    assert!(s0.movies[0].looping);
    assert!(s0.image_layers.len() >= 4, "particle + fire + mapimg + wave");
    // Rich TpWord spans with bold + ruby preserved.
    let msg_layer = &s0.message_layers.as_ref().unwrap()[0];
    assert!(msg_layer.spans.iter().any(|sp| sp.bold && sp.ruby.as_deref() == Some("ルビ")));

    // Snapshot & restore mid-session (verifying all Phase 1-4 objects survive).
    let snap_bytes = serde_json::to_vec(&session.snapshot().unwrap()).unwrap();
    let snap: VmSnapshot = serde_json::from_slice(&snap_bytes).unwrap();
    let mut restored = GameSession::from_snapshot(&mut arc, snap).unwrap();
    assert_eq!(restored.scene().movies.len(), 1);
    assert_eq!(restored.scene().sliders[0].value, 50);

    // Drag slider to 85 -> invokes slider_cb.lsb, sets VOL=85, exits Wait,
    // and executes SaveScreen, CopyFile, GameSave, ListSaveCaption, CallHist, and Text("Saved VOL=85").
    let s1 = restored
        .step(&Input::Slider {
            slider: "bgm_slider".into(),
            value: 85,
        })
        .unwrap();
    assert_eq!(s1.sliders[0].value, 85);
    assert_eq!(s1.captures.len(), 1);
    assert_eq!(s1.captures[0].name, "mem:__savescr.gal");
    assert_eq!(s1.file_copies.len(), 1);
    assert_eq!(s1.file_copies[0].to, "save:__savescr1.gal");
    assert_eq!(s1.save_requests.len(), 1);
    assert_eq!(s1.save_requests[0].slot, 1);
    assert_eq!(s1.save_requests[0].page.as_deref(), Some("main.lsb"));
    assert!(s1.backlog_request.is_some());
    assert!(!s1.history.is_empty());
    assert!(s1.text.contains("Saved VOL=85"), "got: {}", s1.text);

    // Final advance stops movie and terminates cleanly.
    let s2 = restored.step(&Input::Button(-1)).unwrap();
    assert!(s2.finished);
    assert!(s2.movies.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}
