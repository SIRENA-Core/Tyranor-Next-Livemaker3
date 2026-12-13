use livemaker_android::archive::Archive;
use livemaker_android::artwork;
use livemaker_android::gal::GalImage;
use std::path::PathBuf;

const SEED: u32 = 0x75d6ee39;

fn words(out: &mut Vec<u8>, values: &[u32]) {
    for value in values {
        out.extend_from_slice(&value.to_le_bytes());
    }
}

fn field(out: &mut Vec<u8>, data: &[u8]) {
    words(out, &[data.len() as u32]);
    out.extend_from_slice(data);
}

/// A single-frame Gale105 image filled with one RGB color.
fn gal(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
    let row = (width * 3).div_ceil(4) * 4;
    let mut pixels = vec![0u8; row as usize * height as usize];
    for y in 0..height as usize {
        for x in 0..width as usize {
            let offset = y * row as usize + x * 3;
            pixels[offset..offset + 3].copy_from_slice(&[color[2], color[1], color[0]]);
        }
    }
    let mut header = Vec::new();
    words(&mut header, &[0, width, height, 24, 1]);
    header.extend_from_slice(&[0, 0, 1, 0]); // raw compression
    words(&mut header, &[0, 0, 0]);
    let mut data = b"Gale105".to_vec();
    field(&mut data, &header);
    field(&mut data, b"Frame");
    data.extend_from_slice(&[0; 13]);
    words(&mut data, &[1, width, height, 24]);
    words(&mut data, &[0, 0]);
    data.push(1);
    words(&mut data, &[u32::MAX, 255]);
    data.push(0);
    field(&mut data, b"Layer");
    field(&mut data, &pixels);
    field(&mut data, &[]);
    data
}

fn image_track(priority8: i32, priority20: i32, x: i32, y: i32, name: &str) -> Vec<u8> {
    let mut props = [0u8; 138];
    props[8..12].copy_from_slice(&priority8.to_le_bytes());
    props[20..24].copy_from_slice(&priority20.to_le_bytes());
    props[35..39].copy_from_slice(&x.to_le_bytes());
    props[39..43].copy_from_slice(&y.to_le_bytes());
    let mut track = vec![0u8];
    track.extend_from_slice(&props);
    track.extend_from_slice(&(name.len() as u32).to_le_bytes());
    track.extend_from_slice(name.as_bytes());
    track
}

fn audio_track() -> Vec<u8> {
    let mut track = vec![4u8];
    track.extend_from_slice(&[0; 27]);
    track.extend_from_slice(&0u32.to_le_bytes());
    track.extend_from_slice(&[0; 18]);
    track
}

fn kind2_track() -> Vec<u8> {
    let mut track = vec![2u8];
    track.extend_from_slice(&[0xff; 32]);
    track
}

fn cinema(width: u32, height: u32, tracks: &[Vec<u8>], signature: &[u8; 13]) -> Vec<u8> {
    let mut data = signature.to_vec();
    words(&mut data, &[width, height]);
    data.extend_from_slice(&[0; 17]);
    words(&mut data, &[tracks.len() as u32]);
    for track in tracks {
        data.extend_from_slice(track);
    }
    data
}

fn next_key(state: &mut u32) -> u32 {
    *state = state.wrapping_mul(5).wrapping_add(SEED);
    *state
}

/// Write a raw (uncompressed) VF100 container holding the given members.
fn write_vf(members: &[(&str, Vec<u8>)]) -> (PathBuf, PathBuf) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let directory = std::env::temp_dir().join(format!(
        "olivemaker3-cinema-{}-{serial}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("fixture.vf");
    let mut directory_bytes = b"vf".to_vec();
    words(&mut directory_bytes, &[100, members.len() as u32]);
    let mut name_key = 0;
    for (name, _) in members {
        words(&mut directory_bytes, &[name.len() as u32]);
        directory_bytes.extend(
            name.bytes()
                .map(|byte| byte ^ next_key(&mut name_key) as u8),
        );
    }
    let directory_size = 2
        + 8
        + if directory_bytes.len() > 10 {
            directory_bytes.len() - 10
        } else {
            0
        }
        + (members.len() + 1) * 8
        + members.len()
        + 8 * members.len()
        + members.len();
    let mut offsets = Vec::new();
    let mut position = directory_size as u32;
    for (_, data) in members {
        offsets.push(position);
        position += data.len() as u32;
    }
    offsets.push(position);
    let mut offset_key = 0;
    for offset in offsets {
        let mask = next_key(&mut offset_key);
        words(&mut directory_bytes, &[offset ^ mask, 0]);
    }
    directory_bytes.resize(directory_bytes.len() + members.len(), 1);
    directory_bytes.resize(directory_bytes.len() + 8 * members.len(), 0);
    directory_bytes.resize(directory_bytes.len() + members.len(), 0);
    assert_eq!(directory_bytes.len(), directory_size);
    let mut file = directory_bytes;
    for (_, data) in members {
        file.extend_from_slice(data);
    }
    std::fs::write(&path, file).unwrap();
    (path, directory)
}

fn load(scene: Vec<u8>, extra: &[(&str, Vec<u8>)]) -> (Archive, PathBuf) {
    let mut members = vec![
        ("scene/history.lcm", scene),
        ("art/red.gal", gal(1, 1, [255, 0, 0])),
        ("art/green.gal", gal(1, 1, [0, 255, 0])),
    ];
    members.extend(extra.iter().map(|(name, data)| (*name, data.clone())));
    let (path, directory) = write_vf(&members);
    (Archive::open(&path).unwrap(), directory)
}

fn render(scene: Vec<u8>) -> GalImage {
    let (mut archive, directory) = load(scene, &[]);
    let poster = artwork(&mut archive, "scene/history.lcm", 0).unwrap();
    std::fs::remove_dir_all(directory).ok();
    poster
}

#[test]
fn composites_initial_image_tracks_and_ignores_audio_tracks() {
    let scene = cinema(
        4,
        3,
        &[
            image_track(2, 0, 0, 0, "../art/red.gal"),
            image_track(1, 0, 2, 1, "../art/green.gal"),
            audio_track(),
        ],
        b"LiveCinema108",
    );
    let poster = render(scene);
    assert_eq!((poster.width, poster.height), (4, 3));
    // Green has the lower priority; red is drawn last and overlaps it at (0,0).
    assert_eq!(&poster.rgba[0..4], &[255, 0, 0, 255]);
    assert_eq!(&poster.rgba[8..12], &[0, 0, 0, 0]);
    assert_eq!(&poster.rgba[24..28], &[0, 255, 0, 255]);
}

#[test]
fn priority_falls_back_to_offset_twenty() {
    let scene = cinema(
        2,
        1,
        &[
            image_track(0, 1, 0, 0, "../art/red.gal"),
            image_track(0, 2, 0, 0, "../art/green.gal"),
        ],
        b"LiveCinema106",
    );
    assert_eq!(&render(scene).rgba[0..4], &[0, 255, 0, 255]);
}

#[test]
fn trailing_kind_two_track_no_longer_fails_image_tracks() {
    let tracks = [
        image_track(2, 0, 0, 0, "../art/red.gal"),
        image_track(1, 0, 2, 1, "../art/green.gal"),
    ];
    let without = render(cinema(4, 3, &tracks, b"LiveCinema108"));
    let mut with_tracks = tracks.to_vec();
    with_tracks.push(kind2_track());
    let with = render(cinema(4, 3, &with_tracks, b"LiveCinema108"));
    assert_eq!(without, with);
}

#[test]
fn rejects_bad_signatures_and_truncated_tracks() {
    let (mut archive, directory) = load(
        cinema(
            2,
            2,
            &[image_track(1, 0, 0, 0, "../art/red.gal")],
            b"LiveCinema999",
        ),
        &[],
    );
    assert!(artwork(&mut archive, "scene/history.lcm", 0).is_err());
    std::fs::remove_dir_all(directory).ok();

    let scene = cinema(
        2,
        2,
        &[image_track(1, 0, 0, 0, "../art/red.gal")],
        b"LiveCinema108",
    );
    let (mut archive, directory) = load(scene[..scene.len() - 1].to_vec(), &[]);
    assert!(artwork(&mut archive, "scene/history.lcm", 0).is_err());
    std::fs::remove_dir_all(directory).ok();

    let mut scene = cinema(
        2,
        2,
        &[image_track(1, 0, 0, 0, "../art/red.gal")],
        b"LiveCinema108",
    );
    scene[13..17].copy_from_slice(&0u32.to_le_bytes());
    let (mut archive, directory) = load(scene, &[]);
    assert!(artwork(&mut archive, "scene/history.lcm", 0).is_err());
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn missing_scene_member_is_an_error() {
    let (mut archive, directory) = load(
        cinema(
            1,
            1,
            &[image_track(1, 0, 0, 0, "../art/red.gal")],
            b"LiveCinema108",
        ),
        &[],
    );
    assert!(artwork(&mut archive, "scene/missing.lcm", 0).is_err());
    std::fs::remove_dir_all(directory).ok();
}

fn image_track_v113(
    prev: i32,
    duration: i32,
    priority: i32,
    start: i32,
    track_name: &str,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    name: &str,
) -> Vec<u8> {
    let mut track = vec![0u8];
    let mut common = [0u8; 27];
    common[0..4].copy_from_slice(&prev.to_le_bytes());
    common[4..8].copy_from_slice(&duration.to_le_bytes());
    common[8..12].copy_from_slice(&priority.to_le_bytes());
    common[12..16].copy_from_slice(&start.to_le_bytes());
    track.extend_from_slice(&common);
    field(&mut track, track_name.as_bytes());
    let mut body = [0u8; 135];
    body[8..12].copy_from_slice(&x0.to_le_bytes());
    body[12..16].copy_from_slice(&y0.to_le_bytes());
    body[16..20].copy_from_slice(&x1.to_le_bytes());
    body[20..24].copy_from_slice(&y1.to_le_bytes());
    track.extend_from_slice(&body);
    field(&mut track, name.as_bytes());
    track
}

fn box_track_v113(
    prev: i32,
    duration: i32,
    priority: i32,
    start: i32,
    track_name: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    alpha0: i32,
    alpha1: i32,
    bgr0: u32,
    bgr1: u32,
) -> Vec<u8> {
    let mut track = vec![2u8];
    let mut common = [0u8; 27];
    common[0..4].copy_from_slice(&prev.to_le_bytes());
    common[4..8].copy_from_slice(&duration.to_le_bytes());
    common[8..12].copy_from_slice(&priority.to_le_bytes());
    common[12..16].copy_from_slice(&start.to_le_bytes());
    track.extend_from_slice(&common);
    field(&mut track, track_name.as_bytes());
    let mut body = [0u8; 116];
    body[0..4].copy_from_slice(&x.to_le_bytes());
    body[4..8].copy_from_slice(&y.to_le_bytes());
    body[8..12].copy_from_slice(&x.to_le_bytes());
    body[12..16].copy_from_slice(&y.to_le_bytes());
    body[18..22].copy_from_slice(&alpha0.to_le_bytes());
    body[22..26].copy_from_slice(&alpha1.to_le_bytes());
    body[26..30].copy_from_slice(&w.to_le_bytes());
    body[30..34].copy_from_slice(&h.to_le_bytes());
    body[34..38].copy_from_slice(&w.to_le_bytes());
    body[38..42].copy_from_slice(&h.to_le_bytes());
    body[42..46].copy_from_slice(&bgr0.to_le_bytes());
    body[46..50].copy_from_slice(&bgr1.to_le_bytes());
    track.extend_from_slice(&body);
    track
}

fn text_track_v113(duration: i32, text: &str, font: &str) -> Vec<u8> {
    let mut track = vec![1u8];
    let mut common = [0u8; 27];
    common[0..4].copy_from_slice(&(-1i32).to_le_bytes());
    common[4..8].copy_from_slice(&duration.to_le_bytes());
    common[8..12].copy_from_slice(&1i32.to_le_bytes());
    track.extend_from_slice(&common);
    field(&mut track, b"label");
    track.extend_from_slice(&[0u8; 135]);
    field(&mut track, text.as_bytes());
    track.push(1);
    field(&mut track, font.as_bytes());
    track.extend_from_slice(&[0u8; 14]);
    track
}

#[test]
fn livecinema_113_animates_motion_chained_tracks_and_box_overlays() {
    // Track 0: red pixel moves from (0,0) -> (2,0) over frames 0..10.
    // Track 1: chained after track 0 (frames 10..20), green pixel at (3,0).
    // Track 2: kind-1 text track (parsed cleanly without breaking later tracks).
    // Track 3: kind-2 filled box at (0,1) 2x1 fading blue (BGR 0xFF0000 -> RGB 0,0,255) from alpha 0 -> 255 over 0..20.
    let scene = cinema(
        4,
        2,
        &[
            image_track_v113(-1, 10, 1, 0, "move", 0, 0, 2, 0, "../art/red.gal"),
            image_track_v113(0, 10, 1, 0, "next", 3, 0, 3, 0, "../art/green.gal"),
            text_track_v113(20, "Title", "Gothic"),
            box_track_v113(
                -1,
                20,
                2,
                0,
                "flash",
                0,
                1,
                2,
                1,
                0,
                255,
                0x00ff_0000,
                0x00ff_0000,
            ),
        ],
        b"LiveCinema113",
    );
    let frames = livemaker_android::cinema::frame_count(&scene).unwrap();
    assert!(frames > 1, "animated LiveCinema must expose multiple frames");

    let (mut archive, directory) = load(scene, &[]);
    let first = artwork(&mut archive, "scene/history.lcm", 0).unwrap();
    assert_eq!(&first.rgba[0..4], &[255, 0, 0, 255], "red at (0,0) on frame 0");
    assert_eq!(
        &first.rgba[16..20],
        &[0, 0, 0, 0],
        "box alpha is 0 on frame 0 at (0,1)"
    );

    let last = artwork(&mut archive, "scene/history.lcm", frames - 1).unwrap();
    assert_eq!(
        &last.rgba[12..16],
        &[0, 255, 0, 255],
        "chained green track active at (3,0) on final frame"
    );
    assert_eq!(
        &last.rgba[16..20],
        &[0, 0, 255, 255],
        "kind-2 box fully opaque blue at (0,1) on final frame"
    );
    std::fs::remove_dir_all(directory).ok();
}
