use livemaker_android::gal::{
    decode, decode_frame, decode_frame_with_key, dimensions, frame_count, GalImage,
};
use miniz_oxide::deflate::compress_to_vec_zlib;

fn words(out: &mut Vec<u8>, values: &[u32]) {
    for value in values {
        out.extend_from_slice(&value.to_le_bytes());
    }
}

fn field(out: &mut Vec<u8>, data: &[u8]) {
    words(out, &[data.len() as u32]);
    out.extend_from_slice(data);
}

struct Layer<'a> {
    pixels: &'a [u8],
    alpha: &'a [u8],
    alpha_enabled: bool,
    left: i32,
    visible: bool,
    key: u32,
    opacity: u32,
}

impl<'a> Layer<'a> {
    fn new(pixels: &'a [u8]) -> Self {
        Self {
            pixels,
            alpha: &[],
            alpha_enabled: false,
            left: 0,
            visible: true,
            key: u32::MAX,
            opacity: 255,
        }
    }
}

fn header(
    width: u32,
    height: u32,
    bits: u32,
    tile: (u32, u32),
    compressed: bool,
    frames: u32,
) -> Vec<u8> {
    let mut header = Vec::new();
    words(&mut header, &[0, width, height, bits, frames]);
    header.extend_from_slice(&[0, 0, u8::from(!compressed), 0]);
    words(&mut header, &[0, tile.0, tile.1]);
    header
}

fn push_layers(data: &mut Vec<u8>, compressed: bool, layers: &[Layer<'_>]) {
    for layer in layers {
        words(data, &[layer.left as u32, 0]);
        data.push(u8::from(layer.visible));
        words(data, &[layer.key, layer.opacity]);
        data.push(u8::from(layer.alpha_enabled));
        field(data, b"Layer");
        for plane in [layer.pixels, layer.alpha] {
            if compressed && !plane.is_empty() {
                field(data, &compress_to_vec_zlib(plane, 3));
            } else {
                field(data, plane);
            }
        }
    }
}

fn fixture(
    size: (u32, u32),
    bits: u32,
    tile: (u32, u32),
    compressed: bool,
    palette: &[u8],
    layers: &[Layer<'_>],
) -> Vec<u8> {
    let (width, height) = size;
    let mut data = if compressed {
        b"Gale106".to_vec()
    } else {
        b"Gale105".to_vec()
    };
    field(&mut data, &header(width, height, bits, tile, compressed, 1));
    field(&mut data, b"Frame");
    words(&mut data, &[u32::MAX]);
    data.extend_from_slice(&[0; 9]);
    words(&mut data, &[layers.len() as u32, width, height, bits]);
    data.extend_from_slice(palette);
    push_layers(&mut data, compressed, layers);
    data
}

/// Build a multi-frame Gale105/106 image. Each frame carries the inferred
/// per-frame block `(first, second)` followed by `first + second` opaque
/// 16-byte entries.
fn multi_fixture(
    size: (u32, u32),
    bits: u32,
    tile: (u32, u32),
    compressed: bool,
    palette: &[u8],
    frames: &[(&str, &[Layer<'_>], (u32, u32))],
) -> Vec<u8> {
    let (width, height) = size;
    let mut data = if compressed {
        b"Gale106".to_vec()
    } else {
        b"Gale105".to_vec()
    };
    field(
        &mut data,
        &header(width, height, bits, tile, compressed, frames.len() as u32),
    );
    for (name, layers, block) in frames {
        field(&mut data, name.as_bytes());
        words(&mut data, &[u32::MAX]);
        data.extend_from_slice(&[0; 9]);
        words(&mut data, &[layers.len() as u32, width, height, bits]);
        data.extend_from_slice(palette);
        push_layers(&mut data, compressed, layers);
        words(&mut data, &[block.0, block.1]);
        data.resize(data.len() + (block.0 as usize + block.1 as usize) * 16, 0);
    }
    data
}

#[test]
fn raw_bgr_scanlines_and_alpha_use_separate_padded_strides() {
    let pixels = [
        3, 2, 1, 6, 5, 4, 9, 8, 7, 200, 201, 202, // row 1
        12, 11, 10, 15, 14, 13, 18, 17, 16, 203, 204, 205, // row 2
    ];
    let layer = Layer {
        alpha: &[0, 64, 255, 206, 1, 128, 253, 207],
        alpha_enabled: true,
        key: 0x040506,
        ..Layer::new(&pixels)
    };
    let encoded = fixture((3, 2), 24, (0, 0), false, &[], &[layer]);
    assert_eq!(
        decode(&encoded).unwrap(),
        GalImage {
            width: 3,
            height: 2,
            rgba: vec![
                1, 2, 3, 0, 4, 5, 6, 64, 7, 8, 9, 255, 10, 11, 12, 1, 13, 14, 15, 128, 16, 17, 18,
                253,
            ],
        }
    );
}

#[test]
fn indexed_planes_expand_bgrx_and_keep_their_alpha() {
    let mut palette = [0; 64];
    palette[4..8].copy_from_slice(&[9, 8, 7, 149]);
    palette[8..12].copy_from_slice(&[6, 5, 4, 123]);
    let encoded = fixture(
        (3, 2),
        4,
        (0, 0),
        false,
        &palette,
        &[Layer::new(&[0x12, 0x10, 0x21, 0x20])],
    );
    assert_eq!(
        decode(&encoded).unwrap().rgba,
        [7, 8, 9, 255, 4, 5, 6, 255, 7, 8, 9, 255, 4, 5, 6, 255, 7, 8, 9, 255, 4, 5, 6, 255,]
    );

    let mut palette = palette.to_vec();
    palette.resize(1024, 0);
    let layer = Layer {
        alpha: &[31, 79, 127, 251],
        alpha_enabled: true,
        ..Layer::new(&[2, 1, 2, 250])
    };
    let encoded = fixture((3, 1), 8, (0, 0), true, &palette, &[layer]);
    assert_eq!(
        decode(&encoded).unwrap().rgba,
        [4, 5, 6, 31, 7, 8, 9, 79, 4, 5, 6, 127]
    );
}

#[test]
fn compressed_tiles_can_reuse_earlier_tiles_and_clip_at_an_edge() {
    let mut pixels = Vec::new();
    words(
        &mut pixels,
        &[u32::MAX, 0, u32::MAX - 1, 0, u32::MAX - 1, 1],
    );
    pixels.extend_from_slice(&[0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255]);
    let encoded = fixture((5, 2), 24, (2, 2), true, &[], &[Layer::new(&pixels)]);
    let rgb = decode(&encoded).unwrap().rgba;
    let red = [255, 0, 0, 255];
    let green = [0, 255, 0, 255];
    let blue = [0, 0, 255, 255];
    let white = [255, 255, 255, 255];
    assert_eq!(
        rgb,
        [red, green, red, green, red, blue, white, blue, white, blue].concat()
    );
}

#[test]
fn first_frame_composites_visible_layers_with_key_opacity_and_origin() {
    let bottom = Layer::new(&[0, 0, 255, 0, 0, 255, 0, 0]);
    let middle = Layer {
        alpha_enabled: true, // Empty alpha field, as generated by the editor.
        key: 0x0a141e,
        opacity: 128,
        ..Layer::new(&[30, 20, 10, 255, 0, 0, 0, 0])
    };
    let top = Layer {
        left: -1,
        ..Layer::new(&[0, 0, 0, 0, 255, 0, 0, 0])
    };
    let hidden = Layer {
        visible: false,
        ..Layer::new(&[255; 8])
    };
    let encoded = fixture(
        (2, 1),
        24,
        (0, 0),
        true,
        &[],
        &[bottom, middle, top, hidden],
    );
    assert_eq!(
        decode(&encoded).unwrap().rgba,
        [0, 255, 0, 255, 127, 0, 128, 255]
    );

    let single = Layer {
        key: 0x0a141e,
        ..Layer::new(&[30, 20, 10, 255, 0, 0, 0, 0])
    };
    let encoded = fixture((2, 1), 24, (0, 0), true, &[], &[single]);
    assert_eq!(
        decode(&encoded).unwrap().rgba,
        [10, 20, 30, 0, 0, 0, 255, 255]
    );
}

#[test]
fn rejects_truncated_images_and_invalid_tile_references() {
    let encoded = fixture((2, 1), 24, (0, 0), true, &[], &[Layer::new(&[0; 8])]);
    for end in 0..encoded.len() {
        assert!(decode(&encoded[..end]).is_err(), "accepted {end} bytes");
    }
    let mut invalid = Vec::new();
    words(&mut invalid, &[u32::MAX - 1, 0]);
    let encoded = fixture((1, 1), 24, (1, 1), false, &[], &[Layer::new(&invalid)]);
    assert_eq!(decode(&encoded).unwrap_err(), "Invalid GAL tile reference");
}

fn x200_header(width: u32, height: u32, alpha_on: bool) -> Vec<u8> {
    let xml = format!(
        r#"<Frames Version="200" Width="{width}" Height="{height}" Bpp="24" Count="1" CompType="2">
             <Frame Name="Frame1" Count="1" Count="0">
               <Layers Count="1">
                 <Layer Name="Layer1" AlphaOn="{}"/>
               </Layers>
             </Frame>
           </Frames>"#,
        u8::from(alpha_on)
    );
    let mut xml = xml.into_bytes();
    // "画像" in CP932. A UTF-8-only XML reader would reject the name.
    let name_start = xml.windows(6).position(|bytes| bytes == b"Layer1").unwrap();
    xml.splice(name_start..name_start + 6, [0x89, 0xe6, 0x91, 0x9c]);
    let mut out = b"GaleX200".to_vec();
    field(&mut out, &compress_to_vec_zlib(&xml, 3));
    out
}

#[test]
fn dimensions_can_be_read_before_pixel_data() {
    let binary = fixture((2, 1), 24, (0, 0), true, &[], &[Layer::new(&[0; 8])]);
    assert_eq!(dimensions(&binary[..23]).unwrap(), (2, 1));
    assert_eq!(dimensions(&x200_header(3, 2, true)).unwrap(), (3, 2));
    assert!(dimensions(&x200_header(0, 2, false)).is_err());
}

#[test]
fn x200_jpeg_uses_rgb_order_and_a_separately_padded_zlib_alpha_plane() {
    // A generated 3x2 swatch. The JPEG decoder returns compact RGB rows.
    let jpeg = include_bytes!("fixtures/x200-color.jpg");
    for (alpha_on, expected) in [(true, [0, 25, 255, 222, 128, 35]), (false, [255; 6])] {
        let mut encoded = x200_header(3, 2, alpha_on);
        field(&mut encoded, jpeg);
        if alpha_on {
            field(
                &mut encoded,
                &compress_to_vec_zlib(&[0, 25, 255, 99, 222, 128, 35, 77], 3),
            );
        } else {
            field(&mut encoded, &[]);
        }
        let image = decode(&encoded).unwrap();
        assert_eq!((image.width, image.height), (3, 2));
        for (pixel, coverage) in image.rgba.as_chunks::<4>().0.iter().zip(expected) {
            assert_eq!(*pixel, [29, 80, 159, coverage]);
        }
        assert!(decode(&encoded[..encoded.len() - 1]).is_err());
    }
    let mut invalid = x200_header(2, 3, false);
    field(&mut invalid, jpeg);
    field(&mut invalid, &[]);
    assert_eq!(
        decode(&invalid).unwrap_err(),
        "GAL JPEG dimensions or pixel depth differ from the frame"
    );
}

const FRAME_A: [u8; 16] = [1, 2, 3, 4, 5, 6, 0, 0, 7, 8, 9, 10, 11, 12, 0, 0];
const FRAME_B: [u8; 16] = [21, 22, 23, 24, 25, 26, 0, 0, 27, 28, 29, 30, 31, 32, 0, 0];

#[test]
fn multi_frame_gal_parses_the_whole_frame_table() {
    let encoded = multi_fixture(
        (2, 2),
        24,
        (0, 0),
        false,
        &[],
        &[
            ("Frame1", &[Layer::new(&FRAME_A)], (0, 0)),
            ("Frame2", &[Layer::new(&FRAME_B)], (0, 0)),
        ],
    );
    assert_eq!(frame_count(&encoded).unwrap(), 2);
    let first = decode(&encoded).unwrap();
    assert_eq!(first, decode_frame(&encoded, 0).unwrap());
    assert_eq!(
        first.rgba,
        [3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255]
    );
    let second = decode_frame(&encoded, 1).unwrap();
    assert_eq!(
        second.rgba,
        [23, 22, 21, 255, 26, 25, 24, 255, 29, 28, 27, 255, 32, 31, 30, 255]
    );
    assert!(decode_frame(&encoded, 2).is_err());
    // Truncating the second frame (and the frame table block) fails cleanly.
    let second_name = encoded
        .windows(6)
        .position(|bytes| bytes == b"Frame2")
        .unwrap();
    assert!(decode_frame(&encoded[..second_name + 2], 1).is_err());
    assert!(frame_count(&encoded[..second_name + 2]).is_err());
    let mut short = encoded.clone();
    short.pop();
    assert!(frame_count(&short).is_err());
}

#[test]
fn multi_frame_tiles_can_reference_the_same_tile_of_an_earlier_frame() {
    let mut literal = Vec::new();
    for _ in 0..4 {
        words(&mut literal, &[u32::MAX, 0]);
    }
    literal.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    let mut copies = Vec::new();
    for _ in 0..4 {
        words(&mut copies, &[0, 0]); // frame 0, layer 0, same tile position
    }
    let encoded = multi_fixture(
        (2, 2),
        24,
        (1, 1),
        false,
        &[],
        &[
            ("Frame1", &[Layer::new(&literal)], (0, 0)),
            ("Frame2", &[Layer::new(&copies)], (0, 1)),
        ],
    );
    let first = decode_frame(&encoded, 0).unwrap();
    let second = decode_frame(&encoded, 1).unwrap();
    assert_eq!(first, second);

    let mut future = Vec::new();
    for _ in 0..4 {
        words(&mut future, &[1, 0]); // frame 1 from frame 0 is not available
    }
    let bad = multi_fixture(
        (2, 2),
        24,
        (1, 1),
        false,
        &[],
        &[("Frame1", &[Layer::new(&future)], (0, 0))],
    );
    assert!(decode_frame(&bad, 0).is_err());
    assert_eq!(
        decode_frame(&bad, 1).unwrap_err(),
        "GAL frame 1 is out of range"
    );
}

fn x200_frames(width: u32, height: u32, entries: &[bool]) -> Vec<u8> {
    let mut frames = String::new();
    for (index, alpha) in entries.iter().enumerate() {
        frames.push_str(&format!(
            r#"<Frame Name="Frame{index}" Count="1"><Layers Count="1"><Layer Name="Layer1" AlphaOn="{}"/></Layers></Frame>"#,
            u8::from(*alpha)
        ));
    }
    let xml = format!(
        r#"<Frames Version="200" Width="{width}" Height="{height}" Bpp="24" Count="{}" CompType="1">{frames}</Frames>"#,
        entries.len()
    );
    let mut out = b"GaleX200".to_vec();
    field(&mut out, &compress_to_vec_zlib(xml.as_bytes(), 3));
    out
}

#[test]
fn x200_frames_are_decoded_individually() {
    let mut encoded = x200_frames(2, 1, &[false, false]);
    for pixels in [
        &[10u8, 20, 30, 40, 50, 60, 0, 0][..],
        &[1, 2, 3, 4, 5, 6, 0, 0][..],
    ] {
        field(&mut encoded, pixels);
        field(&mut encoded, &[]);
    }
    assert_eq!(frame_count(&encoded).unwrap(), 2);
    let first = decode(&encoded).unwrap();
    assert_eq!(first, decode_frame(&encoded, 0).unwrap());
    assert_eq!(first.rgba, [30, 20, 10, 255, 60, 50, 40, 255]);
    assert_eq!(
        decode_frame(&encoded, 1).unwrap().rgba,
        [3, 2, 1, 255, 6, 5, 4, 255]
    );
    assert!(decode_frame(&encoded, 2).is_err());
    assert!(decode_frame(&encoded[..encoded.len() - 1], 1).is_err());
}

#[test]
fn indexed_gal_keys_out_green_palette_index_and_solid_alpha_fallback() {
    // 8-bit cursor sprite whose palette index 0 is #00FF00 green and index 1 is white.
    let mut palette = vec![0u8; 1024];
    palette[0..4].copy_from_slice(&[0, 255, 0, 0]); // index 0: BGR green
    palette[4..8].copy_from_slice(&[255, 255, 255, 0]); // index 1: white
    let layer = Layer {
        key: 0, // palette index 0 is transparent
        ..Layer::new(&[0, 1, 0, 0])
    };
    let encoded = fixture((2, 1), 8, (0, 0), false, &palette, &[layer]);
    assert_eq!(
        decode(&encoded).unwrap().rgba,
        [0, 255, 0, 0, 255, 255, 255, 255]
    );

    // 24-bit sprite with a blank all-255 alpha plane plus #00FF00 TransColor key.
    let pixels = [0, 255, 0, 255, 128, 64, 0, 0];
    let solid_alpha = Layer {
        alpha: &[255, 255, 0, 0],
        alpha_enabled: true,
        key: 0x0000_ff00,
        ..Layer::new(&pixels)
    };
    let encoded = fixture((2, 1), 24, (0, 0), false, &[], &[solid_alpha]);
    assert_eq!(
        decode(&encoded).unwrap().rgba,
        [0, 255, 0, 0, 64, 128, 255, 255]
    );
}

#[test]
fn frame_trans_color_applies_to_gale106_and_x200_including_indexed_x200() {
    // Gale105 with frame-level green key (0x0000FF00) and layer key = -1.
    let mut encoded = b"Gale105".to_vec();
    field(&mut encoded, &header(2, 1, 24, (0, 0), false, 1));
    field(&mut encoded, b"Frame");
    words(&mut encoded, &[0x0000_ff00]);
    encoded.extend_from_slice(&[0; 9]);
    words(&mut encoded, &[1, 2, 1, 24]);
    push_layers(
        &mut encoded,
        false,
        &[Layer::new(&[0, 255, 0, 10, 20, 30, 0, 0])],
    );
    assert_eq!(
        decode(&encoded).unwrap().rgba,
        [0, 255, 0, 0, 30, 20, 10, 255]
    );

    // GaleX200 8-bit indexed cursor with <Frame TransColor="0"> and <RGB> palette.
    let xml = r#"<Frames Version="200" Width="2" Height="1" Bpp="8" Count="1" CompType="1">
      <Frame Name="Frame0" TransColor="0">
        <Layers Count="1" Width="2" Height="1" Bpp="8">
          <RGB>00FF00FFFFFF</RGB>
          <Layer Name="Layer1" TransColor="-1" AlphaOn="0"/>
        </Layers>
      </Frame>
    </Frames>"#;
    let mut x200 = b"GaleX200".to_vec();
    field(&mut x200, &compress_to_vec_zlib(xml.as_bytes(), 3));
    field(&mut x200, &[0, 1, 0, 0]);
    field(&mut x200, &[]);
    assert_eq!(
        decode(&x200).unwrap().rgba,
        [0, 255, 0, 0, 255, 255, 255, 255]
    );
}

#[test]
fn odd_width_4bit_tiles_support_literal_intra_plane_and_cross_frame_copies() {
    // 4-bit palette: index 1 = red, 2 = green, 3 = blue, 4 = white.
    let mut palette = [0u8; 64];
    palette[4..8].copy_from_slice(&[0, 0, 255, 0]);
    palette[8..12].copy_from_slice(&[0, 255, 0, 0]);
    palette[12..16].copy_from_slice(&[255, 0, 0, 0]);
    palette[16..20].copy_from_slice(&[255, 255, 255, 0]);

    // 5x2 image with odd 3x1 tiles -> 2 columns x 2 rows = 4 tiles:
    //   tile 0 (x=0,y=0,w=3): literal [1, 2, 3] -> bytes [0x12, 0x30]
    //   tile 1 (x=3,y=0,w=2): literal [4, 1]    -> bytes [0x41]
    //   tile 2 (x=0,y=1,w=3): -2 copy of tile 0 -> [1, 2, 3]
    //   tile 3 (x=3,y=1,w=2): -2 copy of tile 1 (odd source_x=3) -> [4, 1]
    let mut frame0 = Vec::new();
    words(
        &mut frame0,
        &[u32::MAX, 0, u32::MAX, 0, u32::MAX - 1, 0, u32::MAX - 1, 1],
    );
    frame0.extend_from_slice(&[0x12, 0x30, 0x41]);

    // Frame 1 copies all 4 tiles from Frame 0 layer 0.
    let mut frame1 = Vec::new();
    for _ in 0..4 {
        words(&mut frame1, &[0, 0]);
    }
    let encoded = multi_fixture(
        (5, 2),
        4,
        (3, 1),
        true,
        &palette,
        &[
            ("F0", &[Layer::new(&frame0)], (0, 0)),
            ("F1", &[Layer::new(&frame1)], (0, 0)),
        ],
    );
    let r = [255, 0, 0, 255];
    let g = [0, 255, 0, 255];
    let b = [0, 0, 255, 255];
    let w = [255, 255, 255, 255];
    let expected = [r, g, b, w, r, r, g, b, w, r].concat();
    assert_eq!(decode_frame(&encoded, 0).unwrap().rgba, expected);
    assert_eq!(decode_frame(&encoded, 1).unwrap().rgba, expected);
}

#[test]
fn randomized_gal_and_galex200_unshuffle_tiles_and_scanlines() {
    fn tp_seq(count: usize, seed: u32) -> Vec<usize> {
        let mut cur = 0u32;
        let mut order: Vec<usize> = (0..count).collect();
        let mut seq = Vec::with_capacity(count);
        for _ in 0..count {
            cur = cur.wrapping_mul(5).wrapping_add(seed);
            seq.push(order.remove((cur as usize) % order.len()));
        }
        seq
    }

    let key = 0x1234_5678u32;

    // 1. Untiled randomized Gale105 (3 scanlines of 1x24bpp).
    let logical_rows: [&[u8]; 3] = [
        &[0, 0, 255, 0], // row 0: red
        &[0, 255, 0, 0], // row 1: green
        &[255, 0, 0, 0], // row 2: blue
    ];
    let row_seq = tp_seq(3, key);
    let mut stored_rows = Vec::new();
    for &dst in &row_seq {
        stored_rows.extend_from_slice(logical_rows[dst]);
    }
    let mut hdr = header(1, 3, 24, (0, 0), false, 1);
    hdr[0x15] = 1; // randomized = true
    let mut gal = b"Gale105".to_vec();
    field(&mut gal, &hdr);
    field(&mut gal, b"Frame");
    words(&mut gal, &[u32::MAX]);
    gal.extend_from_slice(&[0; 9]);
    words(&mut gal, &[1, 1, 3, 24]);
    push_layers(&mut gal, false, &[Layer::new(&stored_rows)]);
    let decoded = decode_frame_with_key(&gal, 0, key).unwrap();
    assert_eq!(
        decoded.rgba,
        [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255]
    );

    // 2. Tiled randomized GaleX200 (2x1 pixels with 1x1 tiles, tile 1 copies tile 0).
    let logical_table = [(u32::MAX, 0u32), (u32::MAX - 1, 0u32)];
    let tile_seq = tp_seq(2, key);
    let mut stored_tiles = Vec::new();
    for &dst in &tile_seq {
        words(&mut stored_tiles, &[logical_table[dst].0, logical_table[dst].1]);
    }
    // Literal pixel for tile 0 (BGR blue -> RGBA [0, 0, 255, 255]).
    stored_tiles.extend_from_slice(&[255, 0, 0]);
    let xml = r#"<Frames Version="200" Width="2" Height="1" Bpp="24" Count="1" CompType="1" Randomized="1" BlockWidth="1" BlockHeight="1">
      <Frame Name="Frame0">
        <Layers Count="1" Width="2" Height="1" Bpp="24">
          <Layer Name="Layer1" AlphaOn="0"/>
        </Layers>
      </Frame>
    </Frames>"#;
    let mut x200 = b"GaleX200".to_vec();
    field(&mut x200, &compress_to_vec_zlib(xml.as_bytes(), 3));
    field(&mut x200, &stored_tiles);
    field(&mut x200, &[]);
    let decoded_x200 = decode_frame_with_key(&x200, 0, key).unwrap();
    assert_eq!(decoded_x200.rgba, [0, 0, 255, 255, 0, 0, 255, 255]);
}
