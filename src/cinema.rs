//! LiveCinema (`*.lcm`) timeline parser and multi-frame compositor.
//!
//! Supports `LiveCinema106` through `LiveCinema113` with image (kind 0),
//! text (kind 1, skipped cleanly), filled box/rectangle (kind 2), and audio
//! (kind 4, skipped cleanly) tracks, including `prev_track` keyframe chaining
//! and linear position/size/color/opacity interpolation across timeline frames.
use crate::archive::{Archive, Result};
use crate::gal::{decode, GalImage};
use crate::menu::{relative_member, Reader};

const MAX_SAMPLED_FRAMES: u32 = 16;

fn word(bytes: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn uword(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

/// Priority of a LiveCinema track. Offset 8 holds the editor's draw priority
/// (observed 1..=4 in real files); older/scene tracks use offset 20.
fn track_priority(common: &[u8]) -> i32 {
    let direct = word(common, 8);
    if (1..=4).contains(&direct) {
        direct
    } else {
        word(common, 20)
    }
}

#[derive(Clone, Debug)]
enum VisualTrackKind {
    Image {
        name: String,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    },
    Box {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        w0: i32,
        h0: i32,
        w1: i32,
        h1: i32,
        alpha0: u8,
        alpha1: u8,
        color0: [u8; 3],
        color1: [u8; 3],
    },
}

#[derive(Clone, Debug)]
struct VisualTrack {
    priority: i32,
    start: u32,
    duration: u32,
    static_poster: bool,
    kind: VisualTrackKind,
}

impl VisualTrack {
    fn end(&self) -> u32 {
        self.start.saturating_add(self.duration.max(1))
    }

    fn is_animated(&self) -> bool {
        if self.start > 0 {
            return true;
        }
        if self.static_poster || self.duration <= 1 {
            return false;
        }
        match &self.kind {
            VisualTrackKind::Image { x0, y0, x1, y1, .. } => x0 != x1 || y0 != y1,
            VisualTrackKind::Box {
                x0,
                y0,
                x1,
                y1,
                w0,
                h0,
                w1,
                h1,
                alpha0,
                alpha1,
                color0,
                color1,
            } => {
                x0 != x1
                    || y0 != y1
                    || w0 != w1
                    || h0 != h1
                    || alpha0 != alpha1
                    || color0 != color1
            }
        }
    }

    fn active_at(&self, time: u32, total_frames: u32) -> bool {
        if self.static_poster {
            return self.start == 0;
        }
        let end = self.end();
        (time >= self.start && time < end)
            || (time + 1 == total_frames && end >= total_frames && time >= self.start)
    }

    fn progress_at(&self, time: u32) -> f64 {
        if self.static_poster || self.duration <= 1 {
            return 0.0;
        }
        let elapsed = time.saturating_sub(self.start);
        let denom = self.duration.saturating_sub(1).max(1);
        (f64::from(elapsed) / f64::from(denom)).clamp(0.0, 1.0)
    }
}

struct ParsedCinema {
    width: u32,
    height: u32,
    tracks: Vec<VisualTrack>,
    total_frames: u32,
    sampled_frames: u32,
}

fn bgr_to_rgb(bgr: u32) -> [u8; 3] {
    [(bgr & 0xff) as u8, ((bgr >> 8) & 0xff) as u8, ((bgr >> 16) & 0xff) as u8]
}

fn parse_version(sig: &[u8]) -> Result<u16> {
    if !sig.starts_with(b"LiveCinema") || sig.len() != 13 {
        return Err("Unsupported LiveCinema format".into());
    }
    let ver = std::str::from_utf8(&sig[10..13])
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or("Unsupported LiveCinema format")?;
    if !(106..=113).contains(&ver) {
        return Err("Unsupported LiveCinema format".into());
    }
    Ok(ver)
}

fn parse_cinema(path: &str, bytes: &[u8], resolve_paths: bool) -> Result<ParsedCinema> {
    let mut r = Reader(bytes);
    let version = parse_version(r.take(13)?)?;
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
    let mut track_ends: Vec<u32> = Vec::with_capacity(count as usize);
    let mut tracks: Vec<VisualTrack> = Vec::new();
    let visual_body_len = if version <= 108 { 111 } else { 135 };
    let box_body_len = if version <= 108 { 100 } else { 116 };

    for track_index in 0..count as usize {
        let Ok(kind_slice) = r.take(1) else {
            break;
        };
        let kind = kind_slice[0];
        if !matches!(kind, 0 | 1 | 2 | 4) {
            // Unknown track layout: keep visual tracks collected before it.
            break;
        }
        // Synthetic or truncated non-image tracks (e.g. legacy partial kind-2 fixtures)
        // stop parsing cleanly rather than failing previously collected image tracks.
        if kind == 2 && r.0.len() < 27 + box_body_len {
            break;
        }
        let common = r.take(27)?;
        let prev_track = word(common, 0);
        let raw_duration = word(common, 4);
        let priority = track_priority(common);
        let raw_start = word(common, 12);

        let start = if prev_track >= 0
            && (prev_track as usize) < track_index
            && raw_duration > 0
            && (prev_track as usize) < track_ends.len()
        {
            track_ends[prev_track as usize]
        } else {
            raw_start.max(0) as u32
        };
        let duration = raw_duration.max(0) as u32;
        let end = start.saturating_add(duration.max(1));
        track_ends.push(end);

        if version >= 113 {
            let _track_name = r.string()?;
        }

        match kind {
            0 => {
                let body = r.take(visual_body_len)?;
                let name = r.string()?;
                if !name.is_empty() {
                    let x0 = word(body, 8);
                    let y0 = word(body, 12);
                    let x1 = if raw_duration > 1 { word(body, 16) } else { x0 };
                    let y1 = if raw_duration > 1 { word(body, 20) } else { y0 };
                    let resolved = if resolve_paths {
                        relative_member(path, &name)?
                    } else {
                        name
                    };
                    tracks.push(VisualTrack {
                        priority,
                        start,
                        duration: duration.max(1),
                        static_poster: raw_duration <= 0,
                        kind: VisualTrackKind::Image {
                            name: resolved,
                            x0,
                            y0,
                            x1,
                            y1,
                        },
                    });
                }
            }
            1 => {
                // Text track: consume exact payload so subsequent image/box tracks parse cleanly.
                let _body = r.take(visual_body_len)?;
                let _text = r.string()?;
                let _flag = r.take(1)?;
                let _font = r.string()?;
                let _tail = r.take(14)?;
            }
            2 => {
                if r.0.len() < box_body_len {
                    break;
                }
                let body = r.take(box_body_len)?;
                let x0 = word(body, 0);
                let y0 = word(body, 4);
                let x1 = if raw_duration > 1 { word(body, 8) } else { x0 };
                let y1 = if raw_duration > 1 { word(body, 12) } else { y0 };
                let alpha0 = word(body, 18).clamp(0, 255) as u8;
                let alpha1 = if raw_duration > 1 {
                    word(body, 22).clamp(0, 255) as u8
                } else {
                    alpha0
                };
                let w0 = word(body, 26).max(0);
                let h0 = word(body, 30).max(0);
                let w1 = if raw_duration > 1 {
                    word(body, 34).max(0)
                } else {
                    w0
                };
                let h1 = if raw_duration > 1 {
                    word(body, 38).max(0)
                } else {
                    h0
                };
                let color0 = bgr_to_rgb(uword(body, 42));
                let color1 = if raw_duration > 1 {
                    bgr_to_rgb(uword(body, 46))
                } else {
                    color0
                };
                if w0 > 0 || h0 > 0 || w1 > 0 || h1 > 0 {
                    tracks.push(VisualTrack {
                        priority,
                        start,
                        duration: duration.max(1),
                        static_poster: raw_duration <= 0,
                        kind: VisualTrackKind::Box {
                            x0,
                            y0,
                            x1,
                            y1,
                            w0,
                            h0,
                            w1,
                            h1,
                            alpha0,
                            alpha1,
                            color0,
                            color1,
                        },
                    });
                }
            }
            4 => {
                let _name = r.string()?;
                r.take(18)?;
            }
            _ => unreachable!(),
        }
    }

    let total_frames = tracks.iter().map(VisualTrack::end).max().unwrap_or(1).max(1);
    let animated = total_frames > 1 && tracks.iter().any(VisualTrack::is_animated);
    let sampled_frames = if animated {
        total_frames.min(MAX_SAMPLED_FRAMES).max(2)
    } else {
        1
    };

    Ok(ParsedCinema {
        width,
        height,
        tracks,
        total_frames,
        sampled_frames,
    })
}

/// Returns the number of sampled display frames in a LiveCinema scene (`1` when static).
pub fn frame_count(bytes: &[u8]) -> Result<u32> {
    Ok(parse_cinema("", bytes, false)?.sampled_frames)
}

pub fn poster(archive: &mut Archive, path: &str, bytes: &[u8]) -> Result<GalImage> {
    render_frame(archive, path, bytes, 0)
}

/// Render sampled display frame `frame` of a LiveCinema scene.
pub fn render_frame(
    archive: &mut Archive,
    path: &str,
    bytes: &[u8],
    frame: u32,
) -> Result<GalImage> {
    render_frame_with(path, bytes, frame, |name| archive.read(name))
}

/// Build the poster frame (frame 0) using `read` to resolve the named image members.
#[allow(dead_code)]
pub fn poster_with(
    path: &str,
    bytes: &[u8],
    read: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<GalImage> {
    render_frame_with(path, bytes, 0, read)
}

/// Render sampled display frame `frame` using `read` to resolve named image members.
pub fn render_frame_with(
    path: &str,
    bytes: &[u8],
    frame: u32,
    mut read: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<GalImage> {
    let parsed = parse_cinema(path, bytes, true)?;
    let time = if parsed.sampled_frames <= 1 || frame == 0 {
        0
    } else {
        let clamped = frame.min(parsed.sampled_frames - 1);
        ((u64::from(clamped) * u64::from(parsed.total_frames - 1))
            / u64::from(parsed.sampled_frames - 1)) as u32
    };

    let mut active: Vec<&VisualTrack> = parsed
        .tracks
        .iter()
        .filter(|track| track.active_at(time, parsed.total_frames))
        .collect();
    if active.is_empty() && frame == 0 {
        return Err("No initial image for this LiveCinema scene".into());
    }
    active.sort_by_key(|track| track.priority);

    let pixels = (u64::from(parsed.width) * u64::from(parsed.height)) as usize;
    let mut canvas = GalImage {
        width: parsed.width,
        height: parsed.height,
        rgba: vec![0; pixels * 4],
    };

    for track in active {
        let t = track.progress_at(time);
        match &track.kind {
            VisualTrackKind::Image {
                name,
                x0,
                y0,
                x1,
                y1,
            } => {
                let x = lerp_i32(*x0, *x1, t);
                let y = lerp_i32(*y0, *y1, t);
                let image = decode(&read(name)?).map_err(|e| format!("{name}: {e}"))?;
                composite(&mut canvas, &image, x, y);
            }
            VisualTrackKind::Box {
                x0,
                y0,
                x1,
                y1,
                w0,
                h0,
                w1,
                h1,
                alpha0,
                alpha1,
                color0,
                color1,
            } => {
                let x = lerp_i32(*x0, *x1, t);
                let y = lerp_i32(*y0, *y1, t);
                let w = lerp_i32(*w0, *w1, t).max(0);
                let h = lerp_i32(*h0, *h1, t).max(0);
                let alpha = lerp_u8(*alpha0, *alpha1, t);
                if w > 0 && h > 0 && alpha > 0 {
                    let color = [
                        lerp_u8(color0[0], color1[0], t),
                        lerp_u8(color0[1], color1[1], t),
                        lerp_u8(color0[2], color1[2], t),
                    ];
                    composite_rect(&mut canvas, x, y, w, h, color, alpha);
                }
            }
        }
    }
    Ok(canvas)
}

fn lerp_i32(a: i32, b: i32, t: f64) -> i32 {
    if a == b || t <= 0.0 {
        a
    } else if t >= 1.0 {
        b
    } else {
        (f64::from(a) + f64::from(b - a) * t).round() as i32
    }
}

fn lerp_u8(a: u8, b: u8, t: f64) -> u8 {
    if a == b || t <= 0.0 {
        a
    } else if t >= 1.0 {
        b
    } else {
        (f64::from(a) + (f64::from(b) - f64::from(a)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    }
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
            blend_pixel(
                &mut canvas.rgba[di..di + 4],
                [src.rgba[si], src.rgba[si + 1], src.rgba[si + 2]],
                a,
            );
        }
    }
}

fn composite_rect(
    canvas: &mut GalImage,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    rgb: [u8; 3],
    alpha: u8,
) {
    let a = u32::from(alpha);
    if a == 0 {
        return;
    }
    let y0 = i64::from(y).clamp(0, i64::from(canvas.height));
    let y1 = (i64::from(y) + i64::from(height)).clamp(0, i64::from(canvas.height));
    let x0 = i64::from(x).clamp(0, i64::from(canvas.width));
    let x1 = (i64::from(x) + i64::from(width)).clamp(0, i64::from(canvas.width));
    for dy in y0..y1 {
        for dx in x0..x1 {
            let di = ((dy * i64::from(canvas.width) + dx) * 4) as usize;
            blend_pixel(&mut canvas.rgba[di..di + 4], rgb, a);
        }
    }
}

#[inline]
fn blend_pixel(dst: &mut [u8], src_rgb: [u8; 3], a: u32) {
    let b = u32::from(dst[3]) * (255 - a);
    let alpha = a * 255 + b;
    for c in 0..3 {
        dst[c] = ((u32::from(src_rgb[c]) * a * 255 + u32::from(dst[c]) * b + alpha / 2) / alpha)
            as u8;
    }
    dst[3] = ((alpha + 127) / 255) as u8;
}
