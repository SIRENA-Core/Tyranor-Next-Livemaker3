//! Decoding for the Gale105, Gale106 and GaleX200 images used by LiveMaker.
use miniz_oxide::inflate::decompress_to_vec_zlib_with_limit;
use std::borrow::Cow;

mod x200;

const MAX_PIXELS: usize = 16 * 1024 * 1024;
const MAX_PLANE_BYTES: usize = 64 * 1024 * 1024;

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

    fn unpack<'a>(
        self,
        stored: &'a [u8],
        compressed: bool,
        tile: Option<(usize, usize)>,
    ) -> Result<Cow<'a, [u8]>, String> {
        let stride = self.stride();
        let plane_bytes = stride * self.height;
        let Some((tile_width, tile_height)) = tile else {
            let data = unpack_bytes(stored, compressed, plane_bytes)?;
            if data.len() != plane_bytes {
                return Err("Incorrect GAL scanline data length".into());
            }
            return Ok(data);
        };
        let columns = self.width.div_ceil(tile_width);
        let rows = self.height.div_ceil(tile_height);
        if columns > 1 && self.bits == 4 && tile_width % 2 != 0 {
            return Err("Unsupported odd-width GAL tiles with a 4-bit palette".into());
        }
        let table_bytes = columns * rows * 8;
        let data = unpack_bytes(stored, compressed, table_bytes + plane_bytes)?;
        let mut payload = Reader(&data);
        let mut table = Reader(payload.read(table_bytes)?);
        let mut raster = vec![0; plane_bytes];
        for index in 0..columns * rows {
            // Each entry describes either literal rows, an earlier tile on this
            // plane, or a tile from a different layer/frame.
            let kind = table.word()? as i32;
            let reference = table.word()? as usize;
            let x = (index % columns) * tile_width;
            let y = (index / columns) * tile_height;
            let run_width = tile_width.min(self.width - x);
            let run_height = tile_height.min(self.height - y);
            let run_bytes = self.row_bytes(run_width);
            let dest = y * stride + self.row_bytes(x);
            match kind {
                -1 => {
                    for row in 0..run_height {
                        let start = dest + row * stride;
                        raster[start..start + run_bytes].copy_from_slice(payload.read(run_bytes)?);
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
                    let source = source_y * stride + self.row_bytes(source_x);
                    for row in 0..run_height {
                        let start = source + row * stride;
                        raster.copy_within(start..start + run_bytes, dest + row * stride);
                    }
                }
                _ => return Err("Unsupported GAL tile reference to another layer or frame".into()),
            }
        }
        if !payload.0.is_empty() {
            return Err("Unexpected bytes after GAL tiles".into());
        }
        Ok(Cow::Owned(raster))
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
    fn read(input: &mut Reader<'a>) -> Result<Self, String> {
        let left = input.word()? as i32;
        let top = input.word()? as i32;
        let visible = input.byte()? != 0;
        let key = input.word()?;
        let opacity = u8::try_from(input.word()?).map_err(|_| "Invalid GAL layer opacity")?;
        let alpha_enabled = input.byte()? != 0;
        input.field()?; // Name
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

struct Frame<'a> {
    plane: Plane,
    palette: &'a [u8],
    tile: Option<(usize, usize)>,
    compression: Compression,
}

#[derive(Clone, Copy)]
enum Compression {
    Raw,
    Zlib,
    Jpeg,
}

fn jpeg_colors(data: &[u8], plane: Plane) -> Result<Vec<u8>, String> {
    use jpeg_decoder::{Decoder, PixelFormat};

    let expected = plane.width * plane.height * 3;
    let mut decoder = Decoder::new(data);
    decoder.set_max_decoding_buffer_size(expected);
    decoder
        .read_info()
        .map_err(|error| format!("Invalid GAL JPEG header: {error}"))?;
    let info = decoder.info().ok_or("Missing GAL JPEG dimensions")?;
    if (usize::from(info.width), usize::from(info.height)) != (plane.width, plane.height)
        || info.pixel_format != PixelFormat::RGB24
    {
        return Err("GAL JPEG dimensions or pixel depth differ from the frame".into());
    }
    let colors = decoder
        .decode()
        .map_err(|error| format!("Invalid GAL JPEG data: {error}"))?;
    if colors.len() != expected {
        return Err("Incorrect GAL JPEG scanline data length".into());
    }
    Ok(colors)
}

impl Frame<'_> {
    fn paint(&self, layer: Layer<'_>, rgba: &mut [u8], single: bool) -> Result<(), String> {
        let Plane {
            width,
            height,
            bits,
        } = self.plane;
        let Some((src_x, dst_x, columns)) = overlap(width, layer.left) else {
            return Ok(());
        };
        let Some((src_y, dst_y, rows)) = overlap(height, layer.top) else {
            return Ok(());
        };
        let (colors, stride) = match self.compression {
            Compression::Jpeg => (
                Cow::Owned(jpeg_colors(layer.pixels, self.plane)?),
                width * 3,
            ),
            Compression::Raw | Compression::Zlib => (
                self.plane.unpack(
                    layer.pixels,
                    matches!(self.compression, Compression::Zlib),
                    self.tile,
                )?,
                self.plane.stride(),
            ),
        };
        let alpha_plane = Plane {
            bits: 8,
            ..self.plane
        };
        let alpha_stride = alpha_plane.stride();
        let alpha = if layer.alpha.is_empty() {
            None
        } else {
            Some(alpha_plane.unpack(
                layer.alpha,
                !matches!(self.compression, Compression::Raw),
                self.tile,
            )?)
        };
        for row in 0..rows {
            let color_row = &colors[(src_y + row) * stride..][..stride];
            let alpha_row = alpha
                .as_ref()
                .map(|plane| &plane[(src_y + row) * alpha_stride..]);
            let start = ((dst_y + row) * width + dst_x) * 4;
            let dest = &mut rgba[start..start + columns * 4];
            for (column, dst) in
                (src_x..src_x + columns).zip(dest.as_chunks_mut::<4>().0.iter_mut())
            {
                let bgr = match bits {
                    24 => &color_row[column * 3..][..3],
                    8 => &self.palette[usize::from(color_row[column]) * 4..][..3],
                    4 => {
                        let pair = color_row[column / 2];
                        let index = if column % 2 == 0 {
                            pair >> 4
                        } else {
                            pair & 15
                        };
                        &self.palette[usize::from(index) * 4..][..3]
                    }
                    _ => unreachable!(),
                };
                let [b, g, r] = if matches!(self.compression, Compression::Jpeg) {
                    [bgr[2], bgr[1], bgr[0]]
                } else {
                    bgr.try_into().unwrap()
                };
                let coverage = alpha_row.map_or_else(
                    || u8::from(layer.key != u32::from_le_bytes([b, g, r, 0])) * 255,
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
        Ok(())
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
    read_binary_signature(&mut input)?;
    if input.word()? < 12 {
        return Err("Truncated GAL header".into());
    }
    input.read(4)?; // Header attributes
    let (width, height) = (input.word()?, input.word()?);
    pixel_count(width, height)?;
    Ok((width, height))
}

fn read_binary_signature(input: &mut Reader<'_>) -> Result<(), String> {
    match input.read(7)? {
        b"Gale105" | b"Gale106" => Ok(()),
        version if version.starts_with(b"Gale") => Err(format!(
            "Unsupported GAL version {}",
            String::from_utf8_lossy(version)
        )),
        _ => Err("Missing GAL signature".into()),
    }
}

/// Decode the first display frame of a GAL image.
pub fn decode(bytes: &[u8]) -> Result<GalImage, String> {
    if let Some(data) = bytes.strip_prefix(b"GaleX200") {
        return x200::decode(Reader(data));
    }
    let mut input = Reader(bytes);
    read_binary_signature(&mut input)?;
    let mut header = Reader(input.field()?);
    header.read(4)?; // Header attributes
    let width = header.word()?;
    let height = header.word()?;
    let bits = header.word()? as usize;
    let frames = header.word()?;
    header.read(1)?; // Frame flags
    if header.byte()? != 0 {
        return Err("Randomized GAL tiles are unsupported".into());
    }
    let compression = match header.byte()? {
        0 => Compression::Zlib,
        1 => Compression::Raw,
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
    if !matches!(bits, 4 | 8 | 24) {
        return Err(format!("Unsupported GAL pixel depth {bits}"));
    }
    let pixels = pixel_count(width, height)?;
    if frames == 0 {
        return Err("GAL contains no frames".into());
    }

    input.field()?; // Frame name
    input.read(13)?; // Frame metadata
    let layers = input.word()?;
    if layers == 0 || layers > 64 {
        return Err("Invalid or oversized GAL layer count".into());
    }
    if (input.word()?, input.word()?, input.word()? as usize) != (width, height, bits) {
        return Err("GAL frame dimensions or pixel depth differ from the canvas".into());
    }
    let palette = if bits <= 8 {
        input.read(4 << bits)?
    } else {
        &[]
    };
    let frame = Frame {
        plane: Plane {
            width: width as usize,
            height: height as usize,
            bits,
        },
        palette,
        tile,
        compression,
    };
    let mut rgba = vec![0; pixels * 4];
    for _ in 0..layers {
        let layer = Layer::read(&mut input)?;
        if layer.visible {
            frame.paint(layer, &mut rgba, layers == 1)?;
        }
    }
    Ok(GalImage {
        width,
        height,
        rgba,
    })
}
