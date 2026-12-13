use livemaker_android::{archive::Archive, menu};

fn pascal(buf: &mut Vec<u8>, text: &[u8]) {
    buf.extend((text.len() as u32).to_le_bytes());
    buf.extend(text);
}

#[test]
fn preview_menu_resolves_assets_relative_to_its_folder() {
    let mut data = b"LivePrevMenu100".to_vec();
    data.extend([0; 8]);
    data.extend(1u32.to_le_bytes());
    data.extend(248u32.to_le_bytes());
    data.extend(273u32.to_le_bytes());
    pascal(&mut data, b"..\\art\\button.gal");
    data.push(0);
    pascal(&mut data, b"Start");
    pascal(&mut data, b"hover.gal");
    for _ in 0..5 {
        pascal(&mut data, b"");
    }
    data.extend([0; 8]);
    pascal(&mut data, b"");
    let buttons = menu::parse("ui/menu.lpm", &data).unwrap();
    let button = &buttons[0];
    assert_eq!((button.x, button.y), (248, 273));
    assert_eq!(button.name, "Start");
    assert_eq!(button.image.as_deref(), Some("art/button.gal"));
    assert_eq!(button.selected_image.as_deref(), Some("ui/hover.gal"));
    assert!(menu::parse("menu.lpm", &data).is_err());
    assert!(menu::parse("ui/menu.lpm", &data[..data.len() - 1]).is_err());
}

#[test]
fn external_vf_index_reads_from_the_matching_data_file() {
    // Construct a single stored VF100 entry with an external directory, and a payload at offset zero.
    let mut index = b"vf".to_vec();
    index.extend(100u32.to_le_bytes());
    index.extend(1u32.to_le_bytes());
    index.extend(1u32.to_le_bytes());
    index.push(b'x' ^ 0x39);
    let mask1 = 0x75d6ee39u32;
    let mask2 = mask1.wrapping_mul(5).wrapping_add(mask1);
    for value in [mask1, 0, mask2 ^ 3, 0] {
        index.extend(value.to_le_bytes());
    }
    index.push(1);
    index.extend([0; 9]);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("build/test-data")
        .join(format!("ext-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Game.EXT"), index).unwrap();
    std::fs::write(root.join("GAME.dat"), b"abc").unwrap();
    for file in ["Game.EXT", "GAME.dat"] {
        assert_eq!(
            Archive::open(&root.join(file)).unwrap().read("X").unwrap(),
            b"abc"
        );
    }
    std::fs::write(root.join("GAME.dat"), b"ab").unwrap();
    assert!(Archive::open(&root.join("Game.EXT")).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

fn build_vf_directory(version: u32, members: &[(&str, usize)], data_base: u64) -> Vec<u8> {
    const SEED: u32 = 0x75d6_ee39;
    let next_key = |state: &mut u32| -> u32 {
        *state = state.wrapping_mul(5).wrapping_add(SEED);
        *state
    };
    let mut out = b"vf".to_vec();
    out.extend(version.to_le_bytes());
    out.extend((members.len() as u32).to_le_bytes());
    let mut name_key = 0u32;
    for (name, _) in members {
        out.extend((name.len() as u32).to_le_bytes());
        for &byte in name.as_bytes() {
            out.push(byte ^ (next_key(&mut name_key) as u8));
        }
    }
    let dir_size = out.len() + (members.len() + 1) * 8 + members.len() * 10;
    let start = if data_base == u64::MAX {
        dir_size as u64
    } else {
        data_base
    };
    let mut offsets = Vec::with_capacity(members.len() + 1);
    let mut cursor = start;
    for (_, len) in members {
        offsets.push(cursor);
        cursor += *len as u64;
    }
    offsets.push(cursor);
    let mut offset_key = 0u32;
    for offset in offsets {
        let mask = next_key(&mut offset_key);
        let mask64 = if version >= 101 {
            i64::from(mask as i32) as u64
        } else {
            u64::from(mask)
        };
        let encoded = offset ^ mask64;
        out.extend((encoded as u32).to_le_bytes());
        out.extend(((encoded >> 32) as u32).to_le_bytes());
    }
    out.extend(std::iter::repeat_n(1u8, members.len()));
    out.extend(vec![0u8; members.len() * 8]);
    out.extend(std::iter::repeat_n(0u8, members.len()));
    assert_eq!(out.len(), dir_size);
    out
}

#[test]
fn split_vf_volumes_read_across_part_boundaries_for_embedded_and_external_indices() {
    let payload_a = b"alpha-0123456789";
    let payload_b = b"beta-spanning-across-volumes-XYZ";
    let payload_c = b"gamma-tail";
    let combined = [
        payload_a.as_slice(),
        payload_b.as_slice(),
        payload_c.as_slice(),
    ]
    .concat();

    // 1. Embedded VF102 directory in game.dat split into .dat + .001 + .002.
    let dir = build_vf_directory(
        102,
        &[
            ("a.bin", payload_a.len()),
            ("sub/b.bin", payload_b.len()),
            ("c.bin", payload_c.len()),
        ],
        u64::MAX,
    );
    let mut full = dir;
    full.extend_from_slice(&combined);
    let cut1 = full.len() - payload_c.len() - payload_b.len() / 2;
    let cut2 = full.len() - payload_c.len() / 2;

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("build/test-data")
        .join(format!("split-embedded-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("game.dat"), &full[..cut1]).unwrap();
    std::fs::write(root.join("game.001"), &full[cut1..cut2]).unwrap();
    std::fs::write(root.join("game.002"), &full[cut2..]).unwrap();

    let mut arc = Archive::open(&root.join("game.dat")).unwrap();
    assert_eq!(arc.read("a.bin").unwrap(), payload_a);
    assert_eq!(arc.read("sub/b.bin").unwrap(), payload_b);
    assert_eq!(arc.read("c.bin").unwrap(), payload_c);
    assert_eq!(arc.prefix("sub/b.bin", 22).unwrap(), &payload_b[..22]);

    // Missing final volume must fail cleanly.
    std::fs::remove_file(root.join("game.002")).unwrap();
    assert!(Archive::open(&root.join("game.dat")).is_err());
    std::fs::remove_dir_all(&root).unwrap();

    // 2. External VF102 index (game.ext) with data split across game.dat + game.001.
    let ext_dir = build_vf_directory(
        102,
        &[("first.txt", payload_a.len()), ("cross.txt", payload_b.len())],
        0,
    );
    let ext_data = [payload_a.as_slice(), payload_b.as_slice()].concat();
    let split_at = payload_a.len() + 7;
    let ext_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("build/test-data")
        .join(format!("split-ext-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&ext_root);
    std::fs::create_dir_all(&ext_root).unwrap();
    std::fs::write(ext_root.join("game.ext"), ext_dir).unwrap();
    std::fs::write(ext_root.join("game.dat"), &ext_data[..split_at]).unwrap();
    std::fs::write(ext_root.join("game.001"), &ext_data[split_at..]).unwrap();

    for entry_path in [ext_root.join("game.ext"), ext_root.join("game.dat")] {
        let mut ext_arc = Archive::open(&entry_path).unwrap();
        assert_eq!(ext_arc.read("first.txt").unwrap(), payload_a);
        assert_eq!(ext_arc.read("cross.txt").unwrap(), payload_b);
    }
    std::fs::remove_dir_all(&ext_root).unwrap();
}
