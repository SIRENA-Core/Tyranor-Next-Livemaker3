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
