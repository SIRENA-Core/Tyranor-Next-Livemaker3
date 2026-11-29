//! Poster frame of the LiveCinema image tracks used by preview menus.
use crate::archive::{Archive, Result};
use crate::gal::{decode, GalImage};
use crate::menu::{relative_member, Reader};

fn word(bytes: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

struct ImageTrack {
    priority: i32,
    x: i32,
    y: i32,
    name: String,
}

/// Priority of an image track. Offset 8 holds the editor's draw priority
/// (observed 1..=4 in real files); older/scene tracks use offset 20.
fn image_priority(props: &[u8]) -> i32 {
    let direct = word(props, 8);
    if (1..=4).contains(&direct) {
        direct
    } else {
        word(props, 20)
    }
}

pub fn poster(archive: &mut Archive, path: &str, bytes: &[u8]) -> Result<GalImage> {
    poster_with(path, bytes, |name| archive.read(name))
}

/// Build the poster frame using `read` to resolve the named image members.
pub fn poster_with(
    path: &str,
    bytes: &[u8],
    mut read: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<GalImage> {
    let mut r = Reader(bytes);
    if !matches!(r.take(13)?, b"LiveCinema106" | b"LiveCinema108") {
        return Err("Unsupported LiveCinema format".into());
    }
    let width = r.u32()?;
    let height = r.u32()?;
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || pixels > 4 * 1024 * 1024 {
        return Err("Invalid LiveCinema canvas".into());
    }
    r.take(17)?;
    let count = r.u32()?;
    if count > 4096 {
        return Err("Too many LiveCinema tracks".into());
    }
    let mut images = Vec::new();
    for _ in 0..count {
        match r.take(1)?[0] {
            0 => {
                let props = r.take(138)?;
                let name = r.string()?;
                // Read the image at the beginning of its translation track.
                if word(props, 12) == 0 && !name.is_empty() {
                    images.push(ImageTrack {
                        priority: image_priority(props),
                        x: word(props, 35),
                        y: word(props, 39),
                        name: relative_member(path, &name)?,
                    });
                }
            }
            4 => {
                r.take(27)?;
                r.string()?;
                r.take(18)?;
            }
            // Kind 2 (and any unknown kind) is a non-image track whose layout is
            // not understood. Its size cannot be derived safely, so the tracks
            // after it are ignored rather than guessed; image tracks already
            // collected are still composited.
            _ => break,
        }
    }
    if images.is_empty() {
        return Err("No initial image for this LiveCinema scene".into());
    }
    images.sort_by_key(|p| p.priority);
    let mut canvas = GalImage {
        width,
        height,
        rgba: vec![0; pixels as usize * 4],
    };
    for track in images {
        let image = decode(&read(&track.name)?).map_err(|e| format!("{}: {e}", track.name))?;
        composite(&mut canvas, &image, track.x, track.y);
    }
    Ok(canvas)
}

fn composite(canvas: &mut GalImage, src: &GalImage, x: i32, y: i32) {
    for sy in 0..i64::from(src.height) {
        let dy = i64::from(y) + sy;
        if !(0..i64::from(canvas.height)).contains(&dy) {
            continue;
        }
        let begin = (-i64::from(x)).clamp(0, i64::from(src.width));
        let end = (i64::from(canvas.width) - i64::from(x)).clamp(0, i64::from(src.width));
        for sx in begin..end {
            let si = ((sy * i64::from(src.width) + sx) * 4) as usize;
            let di = ((dy * i64::from(canvas.width) + i64::from(x) + sx) * 4) as usize;
            let a = u32::from(src.rgba[si + 3]);
            if a == 0 {
                continue;
            }
            let b = u32::from(canvas.rgba[di + 3]) * (255 - a);
            let alpha = a * 255 + b;
            for c in 0..3 {
                canvas.rgba[di + c] = ((u32::from(src.rgba[si + c]) * a * 255
                    + u32::from(canvas.rgba[di + c]) * b
                    + alpha / 2)
                    / alpha) as u8;
            }
            canvas.rgba[di + 3] = ((alpha + 127) / 255) as u8;
        }
    }
}
