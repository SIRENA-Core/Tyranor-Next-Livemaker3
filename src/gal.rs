//! Decoding for the Gale100–Gale107 and GaleX200 images used by LiveMaker.
use miniz_oxide::inflate::decompress_to_vec_zlib_with_limit;
use std::borrow::Cow;

mod x200;

const MAX_PIXELS: usize = 16 * 1024 * 1024;
const MAX_PLANE_BYTES: usize = 64 * 1024 * 1024;
/// Upper bound on the number of display frames kept from a GAL frame table.
const MAX_FRAMES: u32 = 256;
/// Upper bound on each count word of a per-frame table block.
const MAX_FRAME_BLOCK_ENTRIES: u32 = 4096;
/// Upper bound on decoded rasters retained for cross-frame tile references.
const MAX_REFERENCE_CACHE: usize = 64 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct GalImage {
    pub width: u32,
    pub height: u32,
    /// Top to bottom, with unpremultiplied RGBA channels.
    pub rgba: Vec<u8>,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn read(&mut self, length: usize) -> Result<&'a [u8], String> {
        let (value, rest) = self.0.split_at_checked(length).ok_or("Truncated GAL")?;
        self.0 = rest;
        Ok(value)
    }

    fn byte(&mut self) -> Result<u8, String> {
        Ok(self.read(1)?[0])
    }

    fn word(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.read(4)?.try_into().unwrap()))
    }

    fn field(&mut self) -> Result<&'a [u8], String> {
        let length = self.word()? as usize;
        self.read(length)
    }
}

struct TpRandom {
    seed: u32,
    current: u32,
}

impl TpRandom {
    fn new(seed: u32) -> Self {
        Self { seed, current: 0 }
    }

    fn next(&mut self) -> u32 {
        self.current = self.current.wrapping_mul(5).wrapping_add(self.seed);
        self.current
    }
}

fn random_sequence(count: usize, seed: u32) -> Vec<usize> {
    let mut rng = TpRandom::new(seed);
    let mut order: Vec<usize> = (0..count).collect();
    let mut seq = Vec::with_capacity(count);
    for _ in 0..count {
        let index = (rng.next() as usize) % order.len();
        seq.push(order.remove(index));
    }
    seq
}

#[inline]
fn read_nibble(row: &[u8], pixel: usize) -> u8 {
    let byte = row[pixel / 2];
    if pixel % 2 == 0 {
        byte >> 4
    } else {
        byte & 0x0f
    }
}

#[inline]
fn write_nibble(row: &mut [u8], pixel: usize, nibble: u8) {
    let slot = &mut row[pixel / 2];
    if pixel % 2 == 0 {
        *slot = (*slot & 0x0f) | (nibble << 4);
    } else {
        *slot = (*slot & 0xf0) | (nibble & 0x0f);
    }
}

/// Decoded rasters of one layer, retained as tile sources for later frames.
pub(super) struct CachedLayer {
    pub(super) pixels: Vec<u8>,
    pub(super) alpha: Option<Vec<u8>>,
}

impl CachedLayer {
    fn len(&self) -> usize {
        self.pixels.len() + self.alpha.as_ref().map_or(0, Vec::len)
    }
}

pub(super) struct CachedFrame {
    pub(super) layers: Vec<CachedLayer>,
}

impl CachedFrame {
    pub(super) fn len(&self) -> usize {
        self.layers.iter().map(CachedLayer::len).sum()
    }
}

fn cached_layer<'a>(
    cache: &'a [CachedFrame],
    current: &'a [CachedLayer],
    frame: usize,
    layer: usize,
    alpha: bool,
) -> Result<&'a [u8], String> {
    let layer = if frame == cache.len() {
        current
            .get(layer)
            .ok_or("GAL tile references a missing layer in the current frame")?
    } else {
        let frame = cache
            .get(frame)
            .ok_or("GAL tile references a frame that is not available")?;
        frame
            .layers
            .get(layer)
            .ok_or("GAL tile references a missing layer")?
    };
    if alpha {
        layer
            .alpha
            .as_deref()
            .ok_or_else(|| "GAL tile references a missing alpha plane".into())
    } else {
        Ok(&layer.pixels)
    }
}

#[derive(Clone, Copy)]
struct Plane {
    width: usize,
    height: usize,
    bits: usize,
}

impl Plane {
    fn row_bytes(self, pixels: usize) -> usize {
        (pixels * self.bits).div_ceil(8)
    }

    fn stride(self) -> usize {
        let bytes = self.row_bytes(self.width);
        if self.bits == 4 {
            bytes
        } else {
            (bytes + 3) & !3
        }
    }

    /// Unpack one color or alpha plane. Tile entries with a non-negative kind
    /// reference the same tile position of an earlier frame (`kind` is the
    /// frame index and the second word is the source layer index), or an
    /// already-decoded layer of the current frame (`kind == cache.len()`).
    fn unpack(
        self,
        stored: &[u8],
        compressed: bool,
        tile: Option<(usize, usize)>,
        randomized: bool,
        key: u32,
        cache: &[CachedFrame],
        current: &[CachedLayer],
        alpha: bool,
    ) -> Result<Vec<u8>, String> {
        let stride = self.stride();
        let plane_bytes = stride * self.height;
        let Some((tile_width, tile_height)) = tile else {
            let data = unpack_bytes(stored, compressed, plane_bytes)?;
            if data.len() != plane_bytes {
                return Err("Incorrect GAL scanline data length".into());
            }
            if !randomized {
                return Ok(data.into_owned());
            }
            let mut raster = vec![0u8; plane_bytes];
            for (src_row, dst_row) in random_sequence(self.height, key).into_iter().enumerate() {
                let src = src_row * stride;
                let dst = dst_row * stride;
                raster[dst..dst + stride].copy_from_slice(&data[src..src + stride]);
            }
            return Ok(raster);
        };
        let columns = self.width.div_ceil(tile_width);
        let rows = self.height.div_ceil(tile_height);
        let count = columns * rows;
        let table_bytes = count * 8;
        let data = unpack_bytes(stored, compressed, table_bytes + plane_bytes)?;
        let mut payload = Reader(&data);
        let mut table = Reader(payload.read(table_bytes)?);
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let kind = table.word()? as i32;
            let reference = table.word()? as usize;
            entries.push((kind, reference));
        }
        if randomized {
            let mut unshuffled = vec![(0i32, 0usize); count];
            for (src_idx, dst_idx) in random_sequence(count, key).into_iter().enumerate() {
                unshuffled[dst_idx] = entries[src_idx];
            }
            entries = unshuffled;
        }
        let nibble_mode = self.bits == 4 && tile_width % 2 != 0;
        let mut raster = vec![0; plane_bytes];
        for (index, (kind, reference)) in entries.into_iter().enumerate() {
            // Each entry describes either literal rows, an earlier tile on this
            // plane, or the same tile of an earlier frame.
            let x = (index % columns) * tile_width;
            let y = (index / columns) * tile_height;
            let run_width = tile_width.min(self.width - x);
            let run_height = tile_height.min(self.height - y);
            let run_bytes = self.row_bytes(run_width);
            match kind {
                -1 => {
                    if nibble_mode {
                        for row in 0..run_height {
                            let literal = payload.read(run_bytes)?;
                            let dst_row = &mut raster[(y + row) * stride..(y + row + 1) * stride];
                            for dx in 0..run_width {
                                write_nibble(dst_row, x + dx, read_nibble(literal, dx));
                            }
                        }
                    } else {
                        let dest = y * stride + self.row_bytes(x);
                        for row in 0..run_height {
                            let start = dest + row * stride;
                            raster[start..start + run_bytes]
                                .copy_from_slice(payload.read(run_bytes)?);
                        }
                    }
                }
                -2 => {
                    if reference >= index {
                        return Err("Invalid GAL tile reference".into());
                    }
                    let source_x = (reference % columns) * tile_width;
                    let source_y = (reference / columns) * tile_height;
                    if source_x + run_width > self.width || source_y + run_height > self.height {
                        return Err("GAL tile reference extends past the source tile".into());
                    }
                    if nibble_mode {
                        for row in 0..run_height {
                            let src_base = (source_y + row) * stride;
                            let dst_base = (y + row) * stride;
                            for dx in 0..run_width {
                                let nibble = read_nibble(
                                    &raster[src_base..src_base + stride],
                                    source_x + dx,
                                );
                                write_nibble(
                                    &mut raster[dst_base..dst_base + stride],
                                    x + dx,
                                    nibble,
                                );
                            }
                        }
                    } else {
                        let dest = y * stride + self.row_bytes(x);
                        let source = source_y * stride + self.row_bytes(source_x);
                        for row in 0..run_height {
                            let start = source + row * stride;
                            raster.copy_within(start..start + run_bytes, dest + row * stride);
                        }
                    }
                }
                kind if kind >= 0 => {
                    let source = cached_layer(cache, current, kind as usize, reference, alpha)?;
                    if source.len() < plane_bytes {
                        return Err("GAL cross-frame tile source is too small".into());
                    }
                    if nibble_mode {
                        for row in 0..run_height {
                            let src_row = &source[(y + row) * stride..(y + row + 1) * stride];
                            let dst_row = &mut raster[(y + row) * stride..(y + row + 1) * stride];
                            for dx in 0..run_width {
                                write_nibble(dst_row, x + dx, read_nibble(src_row, x + dx));
                            }
                        }
                    } else {
                        let start = y * stride + self.row_bytes(x);
                        for row in 0..run_height {
                            let src = start + row * stride;
                            raster[src..src + run_bytes]
                                .copy_from_slice(&source[src..src + run_bytes]);
                        }
                    }
                }
                _ => return Err("Unsupported GAL tile reference".into()),
            }
        }
        if !payload.0.is_empty() {
            return Err("Unexpected bytes after GAL tiles".into());
        }
        Ok(raster)
    }
}

fn unpack_bytes(bytes: &[u8], compressed: bool, limit: usize) -> Result<Cow<'_, [u8]>, String> {
    if limit > MAX_PLANE_BYTES || (!compressed && bytes.len() > limit) {
        return Err("GAL plane exceeds the size limit".into());
    }
    if compressed {
        let unpacked = decompress_to_vec_zlib_with_limit(bytes, limit)
            .map_err(|_| "Invalid or oversized GAL zlib data")?;
        Ok(Cow::Owned(unpacked))
    } else {
        Ok(Cow::Borrowed(bytes))
    }
}

struct Layer<'a> {
    left: i32,
    top: i32,
    visible: bool,
    key: u32,
    opacity: u8,
    pixels: &'a [u8],
    alpha: &'a [u8],
}

impl<'a> Layer<'a> {
    fn read(input: &mut Reader<'a>, version: u16) -> Result<Self, String> {
        let left = input.word()? as i32;
        let top = input.word()? as i32;
        let visible = input.byte()? != 0;
        let key = input.word()?;
        let opacity = u8::try_from(input.word()?).map_err(|_| "Invalid GAL layer opacity")?;
        let alpha_enabled = input.byte()? != 0;
        input.field()?; // Name
        if version >= 107 {
            let _lock = input.byte()?;
        }
        let pixels = input.field()?;
        let alpha = input.field()?;
        Ok(Self {
            left,
            top,
            visible,
            key,
            opacity,
            pixels,
            alpha: if alpha_enabled { alpha } else { &[] },
        })
    }
}

fn over(dst: &mut [u8], src: [u8; 4]) {
    let alpha = u32::from(src[3]);
    if alpha == 0 {
        return;
    }
    if alpha == 255 || dst[3] == 0 {
        dst.copy_from_slice(&src);
        return;
    }
    let src_weight = alpha * 255;
    let dst_weight = u32::from(dst[3]) * (255 - alpha);
    let weight = src_weight + dst_weight;
    for channel in 0..3 {
        let value = u32::from(src[channel]) * src_weight + u32::from(dst[channel]) * dst_weight;
        dst[channel] = ((value + weight / 2) / weight) as u8;
    }
    dst[3] = ((weight + 127) / 255) as u8;
}

fn overlap(length: usize, offset: i32) -> Option<(usize, usize, usize)> {
    let distance = offset.unsigned_abs() as usize;
    if distance >= length {
        return None;
    }
    let length = length - distance;
    Some(if offset >= 0 {
        (0, distance, length)
    } else {
        (distance, 0, length)
    })
}

#[derive(Clone, Copy)]
enum Compression {
    Raw,
    Zlib,
    Jpeg,
}

fn jpeg_colors(data: &[u8], plane: Plane) -> Result<Vec<u8>, String> {
    use jpeg_decoder::{Decoder, PixelFormat};

    let expected_rgb = plane.width * plane.height * 3;
    let mut decoder = Decoder::new(data);
    decoder.set_max_decoding_buffer_size(expected_rgb);
    decoder
        .read_info()
        .map_err(|error| format!("Invalid GAL JPEG header: {error}"))?;
    let info = decoder.info().ok_or("Missing GAL JPEG dimensions")?;
    if (usize::from(info.width), usize::from(info.height)) != (plane.width, plane.height)
        || !matches!(info.pixel_format, PixelFormat::RGB24 | PixelFormat::L8)
    {
        return Err("GAL JPEG dimensions or pixel depth differ from the frame".into());
    }
    let decoded = decoder
        .decode()
        .map_err(|error| format!("Invalid GAL JPEG data: {error}"))?;
    match info.pixel_format {
        PixelFormat::RGB24 => {
            if decoded.len() != expected_rgb {
                return Err("Incorrect GAL JPEG scanline data length".into());
            }
            Ok(decoded)
        }
        PixelFormat::L8 => {
            if decoded.len() != plane.width * plane.height {
                return Err("Incorrect GAL JPEG scanline data length".into());
            }
            let mut rgb = Vec::with_capacity(expected_rgb);
            for luma in decoded {
                rgb.extend_from_slice(&[luma, luma, luma]);
            }
            Ok(rgb)
        }
        _ => unreachable!(),
    }
}

fn paint_layer(
    plane: Plane,
    compression: Compression,
    palette: &[u8],
    layer: &Layer<'_>,
    colors: &[u8],
    alpha: Option<&[u8]>,
    rgba: &mut [u8],
    single: bool,
) {
    let Plane {
        width,
        height,
        bits,
    } = plane;
    let Some((src_x, dst_x, columns)) = overlap(width, layer.left) else {
        return;
    };
    let Some((src_y, dst_y, rows)) = overlap(height, layer.top) else {
        return;
    };
    let stride = if matches!(compression, Compression::Jpeg) {
        width * 3
    } else {
        plane.stride()
    };
    let alpha_stride = Plane { bits: 8, ..plane }.stride();
    // If an editor wrote a solid-opaque (all 255) alpha plane alongside an
    // explicit color key, honor the color key so chroma-keyed sprites/cursors
    // (such as #00FF00 green cutouts) do not render as solid rectangles.
    let alpha_row_active = alpha.filter(|plane_bytes| {
        if layer.key == u32::MAX {
            return true;
        }
        (0..rows).any(|row| {
            let start = (src_y + row) * alpha_stride + src_x;
            plane_bytes[start..start + columns]
                .iter()
                .any(|&value| value != 255)
        })
    });
    for row in 0..rows {
        let color_row = &colors[(src_y + row) * stride..][..stride];
        let alpha_row = alpha_row_active.map(|plane| &plane[(src_y + row) * alpha_stride..]);
        let start = ((dst_y + row) * width + dst_x) * 4;
        let dest = &mut rgba[start..start + columns * 4];
        for (column, dst) in (src_x..src_x + columns).zip(dest.as_chunks_mut::<4>().0.iter_mut()) {
            let (b, g, r, embedded_alpha, palette_index) = if matches!(compression, Compression::Jpeg) {
                let rgb = &color_row[column * 3..][..3];
                (rgb[2], rgb[1], rgb[0], None, None)
            } else {
                match bits {
                    32 => {
                        let px = &color_row[column * 4..][..4];
                        (px[0], px[1], px[2], Some(px[3]), None)
                    }
                    24 => {
                        let bgr = &color_row[column * 3..][..3];
                        (bgr[0], bgr[1], bgr[2], None, None)
                    }
                    16 => {
                        let raw = u16::from_le_bytes([
                            color_row[column * 2],
                            color_row[column * 2 + 1],
                        ]);
                        // BGR;15 (RGB555 little-endian: bits 0..4 = B, 5..9 = G, 10..14 = R)
                        let b5 = (raw & 0x1f) as u8;
                        let g5 = ((raw >> 5) & 0x1f) as u8;
                        let r5 = ((raw >> 10) & 0x1f) as u8;
                        (
                            (b5 << 3) | (b5 >> 2),
                            (g5 << 3) | (g5 >> 2),
                            (r5 << 3) | (r5 >> 2),
                            None,
                            None,
                        )
                    }
                    8 => {
                        let index = usize::from(color_row[column]);
                        let bgr = &palette[index * 4..][..3];
                        (bgr[0], bgr[1], bgr[2], None, Some(index))
                    }
                    4 => {
                        let pair = color_row[column / 2];
                        let index = usize::from(if column % 2 == 0 {
                            pair >> 4
                        } else {
                            pair & 15
                        });
                        let bgr = &palette[index * 4..][..3];
                        (bgr[0], bgr[1], bgr[2], None, Some(index))
                    }
                    _ => return,
                }
            };
            let coverage = alpha_row.map_or_else(
                || {
                    let transparent = if layer.key == u32::MAX {
                        false
                    } else if let Some(index) = palette_index.filter(|_| layer.key < (1u32 << bits))
                    {
                        index == layer.key as usize
                    } else {
                        layer.key == u32::from_le_bytes([b, g, r, 0])
                    };
                    if transparent {
                        0
                    } else {
                        embedded_alpha.unwrap_or(255)
                    }
                },
                |row| row[column],
            );
            let opacity = (u16::from(coverage) * u16::from(layer.opacity) + 127) / 255;
            let pixel = [r, g, b, opacity as u8];
            if single {
                dst.copy_from_slice(&pixel);
            } else {
                over(dst, pixel);
            }
        }
    }
}

fn pixel_count(width: u32, height: u32) -> Result<usize, String> {
    (width as usize)
        .checked_mul(height as usize)
        .filter(|&pixels| pixels > 0 && pixels <= MAX_PIXELS)
        .ok_or_else(|| "Invalid or oversized GAL dimensions".into())
}

/// Read the canvas dimensions from a GAL header. Pixel data is optional.
pub fn dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    if let Some(data) = bytes.strip_prefix(b"GaleX200") {
        return x200::dimensions(Reader(data));
    }
    let mut input = Reader(bytes);
    let version = read_binary_signature(&mut input)?;
    let (width, height) = if version <= 102 {
        input.word()?; // Name length
        (input.word()?, input.word()?)
    } else {
        if input.word()? < 12 {
            return Err("Truncated GAL header".into());
        }
        input.read(4)?; // Header attributes
        (input.word()?, input.word()?)
    };
    pixel_count(width, height)?;
    Ok((width, height))
}

fn read_binary_signature(input: &mut Reader<'_>) -> Result<u16, String> {
    let raw = input.read(7)?;
    let Some(digits) = raw.strip_prefix(b"Gale") else {
        return Err("Missing GAL signature".into());
    };
    let version = std::str::from_utf8(digits)
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|v| (100..=107).contains(v))
        .ok_or_else(|| format!("Unsupported GAL version {}", String::from_utf8_lossy(raw)))?;
    Ok(version)
}

struct FrameSpec<'a> {
    plane: Plane,
    palette: &'a [u8],
    layers: Vec<Layer<'a>>,
}

/// A validated frame table shared by the Gale100–Gale107 decode entry points.
struct Table<'a> {
    tile: Option<(usize, usize)>,
    randomized: bool,
    compression: Compression,
    frames: Vec<FrameSpec<'a>>,
}

impl Table<'_> {
    fn layer_color(
        &self,
        plane: Plane,
        layer: &Layer<'_>,
        cache: &[CachedFrame],
        current: &[CachedLayer],
        key: u32,
    ) -> Result<Vec<u8>, String> {
        match self.compression {
            Compression::Jpeg => jpeg_colors(layer.pixels, plane),
            Compression::Raw => plane.unpack(
                layer.pixels,
                false,
                self.tile,
                self.randomized,
                key,
                cache,
                current,
                false,
            ),
            Compression::Zlib => plane.unpack(
                layer.pixels,
                true,
                self.tile,
                self.randomized,
                key,
                cache,
                current,
                false,
            ),
        }
    }

    fn layer_alpha(
        &self,
        plane: Plane,
        layer: &Layer<'_>,
        cache: &[CachedFrame],
        current: &[CachedLayer],
        key: u32,
    ) -> Result<Option<Vec<u8>>, String> {
        if layer.alpha.is_empty() {
            return Ok(None);
        }
        let alpha_plane = Plane { bits: 8, ..plane };
        let compressed = !matches!(self.compression, Compression::Raw);
        Ok(Some(alpha_plane.unpack(
            layer.alpha,
            compressed,
            self.tile,
            self.randomized,
            key,
            cache,
            current,
            true,
        )?))
    }
}

/// Walk the whole Gale100–Gale107 frame table, validating every frame record.
fn parse_binary_table(bytes: &[u8]) -> Result<Table<'_>, String> {
    let mut input = Reader(bytes);
    let version = read_binary_signature(&mut input)?;
    let (width, height, bits, frames, randomized, compression, tile) = if version <= 102 {
        // Legacy Gale100–102 fixed header (matches pylivemaker GalImagePlugin.py).
        let name_length = input.word()? as usize;
        let width = input.word()?;
        let height = input.word()?;
        let bits = input.word()? as usize;
        // Skip name + 22 fixed trailing header bytes so input lands at offset = name_length + 45.
        input.read(name_length.checked_add(22).ok_or("Invalid GAL header")?)?;
        (width, height, bits, 1u32, false, Compression::Raw, None)
    } else {
        let mut header = Reader(input.field()?);
        header.read(4)?; // Header attributes
        let width = header.word()?;
        let height = header.word()?;
        let bits = header.word()? as usize;
        let frames = header.word()?;
        header.read(1)?; // Frame flags
        let randomized = header.byte()? != 0;
        let compression = match header.byte()? {
            0 => Compression::Zlib,
            1 => Compression::Raw,
            2 => Compression::Jpeg,
            kind => return Err(format!("Unsupported GAL compression {kind}")),
        };
        header.read(5)?; // Compression level and background color
        let tile_width = header.word()? as i32;
        let tile_height = header.word()? as i32;
        let tile = match (tile_width, tile_height) {
            (0, 0) => None,
            (w, h) if w > 0 && h > 0 => Some((w as usize, h as usize)),
            _ => return Err("Invalid GAL tile dimensions".into()),
        };
        (width, height, bits, frames, randomized, compression, tile)
    };
    if !matches!(bits, 4 | 8 | 16 | 24 | 32) {
        return Err(format!("Unsupported GAL pixel depth {bits}"));
    }
    pixel_count(width, height)?;
    if frames == 0 {
        return Err("GAL contains no frames".into());
    }
    if frames > MAX_FRAMES {
        return Err("Too many GAL frames".into());
    }
    let mut table_frames = Vec::with_capacity(frames as usize);
    for _ in 0..frames {
        input.field()?; // Frame name
        let frame_meta = input.read(13)?; // TransColor (4), Delay (4), Disposal (1), ...
        let frame_key = u32::from_le_bytes(frame_meta[..4].try_into().unwrap());
        let layer_count = input.word()?;
        if layer_count == 0 || layer_count > 64 {
            return Err("Invalid or oversized GAL layer count".into());
        }
        let frame_width = input.word()?;
        let frame_height = input.word()?;
        let frame_bits = input.word()? as usize;
        if !matches!(frame_bits, 4 | 8 | 16 | 24 | 32) {
            return Err(format!("Unsupported GAL pixel depth {frame_bits}"));
        }
        pixel_count(frame_width, frame_height)?;
        let palette = if frame_bits <= 8 {
            input.read(4 << frame_bits)?
        } else {
            &[]
        };
        let mut layers = Vec::with_capacity(layer_count as usize);
        for _ in 0..layer_count {
            let mut layer = Layer::read(&mut input, version)?;
            if layer.key == u32::MAX && frame_key != u32::MAX {
                layer.key = frame_key;
            }
            layers.push(layer);
        }
        if frames > 1 {
            let block = input.read(8)?;
            let first = u32::from_le_bytes(block[..4].try_into().unwrap());
            let second = u32::from_le_bytes(block[4..].try_into().unwrap());
            if first > MAX_FRAME_BLOCK_ENTRIES || second > MAX_FRAME_BLOCK_ENTRIES {
                return Err("Oversized GAL frame table block".into());
            }
            let entries = (first as usize + second as usize) * 16;
            input.read(entries)?;
        }
        table_frames.push(FrameSpec {
            plane: Plane {
                width: frame_width as usize,
                height: frame_height as usize,
                bits: frame_bits,
            },
            palette,
            layers,
        });
    }
    if frames > 1 && !input.0.is_empty() {
        return Err("Unexpected bytes after the GAL frame table".into());
    }
    Ok(Table {
        tile,
        randomized,
        compression,
        frames: table_frames,
    })
}

fn decode_table_frame(table: &Table<'_>, index: usize, key: u32) -> Result<GalImage, String> {
    let mut cache: Vec<CachedFrame> = Vec::with_capacity(index);
    let mut cached_bytes = 0;
    for frame_index in 0..=index {
        let spec = &table.frames[frame_index];
        let target = frame_index == index;
        let mut layers = Vec::with_capacity(spec.layers.len());
        for layer in &spec.layers {
            if target && !layer.visible && table.tile.is_none() {
                layers.push(CachedLayer {
                    pixels: Vec::new(),
                    alpha: None,
                });
                continue;
            }
            let colors = table.layer_color(spec.plane, layer, &cache, &layers, key)?;
            let alpha = table.layer_alpha(spec.plane, layer, &cache, &layers, key)?;
            layers.push(CachedLayer {
                pixels: colors,
                alpha,
            });
        }
        if target {
            let pixels = spec.plane.width * spec.plane.height;
            let mut rgba = vec![0; pixels * 4];
            let single = spec.layers.len() == 1;
            for (layer, cached) in spec.layers.iter().zip(layers.iter()) {
                if layer.visible {
                    paint_layer(
                        spec.plane,
                        table.compression,
                        spec.palette,
                        layer,
                        &cached.pixels,
                        cached.alpha.as_deref(),
                        &mut rgba,
                        single,
                    );
                }
            }
            return Ok(GalImage {
                width: spec.plane.width as u32,
                height: spec.plane.height as u32,
                rgba,
            });
        }
        let frame = CachedFrame { layers };
        cached_bytes += frame.len();
        if cached_bytes > MAX_REFERENCE_CACHE {
            return Err("GAL cross-frame tile cache exceeds the size limit".into());
        }
        cache.push(frame);
    }
    Err("GAL frame table is empty".into())
}

/// Number of display frames stored in a GAL image.
pub fn frame_count(bytes: &[u8]) -> Result<u32, String> {
    if let Some(data) = bytes.strip_prefix(b"GaleX200") {
        return x200::frame_count(Reader(data));
    }
    Ok(parse_binary_table(bytes)?.frames.len() as u32)
}

/// Decode one display frame of a GAL image. Frame 0 is the poster frame.
pub fn decode_frame(bytes: &[u8], index: u32) -> Result<GalImage, String> {
    decode_frame_with_key(bytes, index, 0)
}

/// Decode one display frame of a GAL image using an explicit `TpRandom` shuffle
/// key for `Randomized` blocks/scanlines.
pub fn decode_frame_with_key(bytes: &[u8], index: u32, key: u32) -> Result<GalImage, String> {
    if let Some(data) = bytes.strip_prefix(b"GaleX200") {
        return x200::decode_frame(Reader(data), index, key);
    }
    let table = parse_binary_table(bytes)?;
    if index as usize >= table.frames.len() {
        return Err(format!("GAL frame {index} is out of range"));
    }
    decode_table_frame(&table, index as usize, key)
}

/// Decode the first display frame of a GAL image.
pub fn decode(bytes: &[u8]) -> Result<GalImage, String> {
    decode_frame(bytes, 0)
}
