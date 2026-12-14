use super::{
    paint_layer, pixel_count, unpack_bytes, CachedFrame, CachedLayer, Compression, GalImage, Layer,
    Plane, Reader, MAX_FRAMES, MAX_REFERENCE_CACHE,
};
use encoding_rs::{GBK, SHIFT_JIS};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader as XmlReader;

const MAX_COMPRESSED_XML_BYTES: usize = 2 * 1024 * 1024;
const MAX_XML_BYTES: usize = 4 * 1024 * 1024;

fn metadata(input: &mut Reader<'_>) -> Result<String, String> {
    let length = input.word()? as usize;
    if length > MAX_COMPRESSED_XML_BYTES {
        return Err("GaleX200 metadata exceeds the size limit".into());
    }
    let xml = unpack_bytes(input.read(length)?, true, MAX_XML_BYTES)?;
    if let Some(text) = SHIFT_JIS.decode_without_bom_handling_and_without_replacement(&xml) {
        return Ok(text.into_owned());
    }
    if let Some(text) = GBK.decode_without_bom_handling_and_without_replacement(&xml) {
        return Ok(text.into_owned());
    }
    let (text, _) = SHIFT_JIS.decode_without_bom_handling(&xml);
    Ok(text.into_owned())
}

fn xml_reader(metadata: &str) -> XmlReader<&[u8]> {
    let mut xml = XmlReader::from_str(metadata);
    xml.config_mut().trim_text(true);
    xml
}

fn next_tag<'a>(xml: &mut XmlReader<&'a [u8]>) -> Result<Event<'a>, String> {
    loop {
        match xml.read_event().map_err(|error| error.to_string())? {
            Event::Decl(_) | Event::Comment(_) => continue,
            event @ (Event::Start(_) | Event::End(_) | Event::Empty(_)) => return Ok(event),
            _ => return Err("Unexpected content in GaleX200 metadata".into()),
        }
    }
}

fn start<'a>(xml: &mut XmlReader<&'a [u8]>, name: &str) -> Result<BytesStart<'a>, String> {
    match next_tag(xml)? {
        Event::Start(tag) if tag.name().as_ref() == name.as_bytes() => Ok(tag),
        _ => Err(format!("Expected {name} in GaleX200 metadata")),
    }
}

fn numbers<const N: usize>(
    tag: &BytesStart<'_>,
    attributes: [(&[u8], i32); N],
) -> Result<[i32; N], String> {
    let mut values = attributes.map(|(_, default)| default);
    for attr in tag.attributes().with_checks(false) {
        let attr = attr.map_err(|error| error.to_string())?;
        if let Some(index) = attributes
            .iter()
            .position(|(key, _)| *key == attr.key.as_ref())
        {
            let value = attr.unescape_value().map_err(|error| error.to_string())?;
            values[index] = value.parse().map_err(|_| {
                format!(
                    "Invalid GaleX200 {} attribute",
                    String::from_utf8_lossy(attr.key.as_ref())
                )
            })?;
        }
    }
    Ok(values)
}

fn canvas(tag: &BytesStart<'_>) -> Result<(u32, u32), String> {
    let [width, height] = numbers(tag, [(b"Width", 0), (b"Height", 0)])?;
    let (width, height) = (width as u32, height as u32);
    pixel_count(width, height)?;
    Ok((width, height))
}

struct Header {
    width: u32,
    height: u32,
    bits: usize,
    frames: u32,
    randomized: bool,
    compression: Compression,
    tile: Option<(usize, usize)>,
}

fn header(root: &BytesStart<'_>) -> Result<Header, String> {
    let (width, height) = canvas(root)?;
    let [bits, frames, randomized, compression, tile_width, tile_height] = numbers(
        root,
        [
            (b"Bpp", 0),
            (b"Count", 0),
            (b"Randomized", 0),
            (b"CompType", 0),
            (b"BlockWidth", 0),
            (b"BlockHeight", 0),
        ],
    )?;
    if frames <= 0 {
        return Err("GaleX200 contains no frames".into());
    }
    if frames as u32 > MAX_FRAMES {
        return Err("Too many GaleX200 frames".into());
    }
    if !matches!(bits, 4 | 8 | 16 | 24 | 32) {
        return Err(format!("Unsupported GaleX200 pixel depth {bits}"));
    }
    let compression = match compression {
        0 => Compression::Zlib,
        1 => Compression::Raw,
        2 => Compression::Jpeg,
        kind => return Err(format!("Unsupported GaleX200 compression {kind}")),
    };
    let tile = match (tile_width, tile_height) {
        (0, 0) => None,
        (w, h) if w > 0 && h > 0 => Some((w as usize, h as usize)),
        _ => return Err("Invalid GaleX200 tile dimensions".into()),
    };
    Ok(Header {
        width,
        height,
        bits: bits as usize,
        frames: frames as u32,
        randomized: randomized != 0,
        compression,
        tile,
    })
}

pub(super) fn dimensions(mut input: Reader<'_>) -> Result<(u32, u32), String> {
    let metadata = metadata(&mut input)?;
    canvas(&start(&mut xml_reader(&metadata), "Frames")?)
}

pub(super) fn frame_count(mut input: Reader<'_>) -> Result<u32, String> {
    let metadata = metadata(&mut input)?;
    let root = start(&mut xml_reader(&metadata), "Frames")?;
    Ok(header(&root)?.frames)
}

pub(super) fn decode_frame(mut input: Reader<'_>, index: u32, key: u32) -> Result<GalImage, String> {
    let metadata = metadata(&mut input)?;
    let mut xml = xml_reader(&metadata);
    let root = start(&mut xml, "Frames")?;
    let header = header(&root)?;
    if index >= header.frames {
        return Err(format!("GaleX200 frame {index} is out of range"));
    }
    let bits = header.bits;
    let (width, height) = (header.width, header.height);
    let mut cache: Vec<CachedFrame> = Vec::with_capacity(index as usize);
    let mut cached_bytes = 0usize;
    let keep_cache = header.tile.is_some();
    // The LiveMaker writer can emit two Count attributes on Frame.
    for frame_index in 0..header.frames {
        let frame_tag = start(&mut xml, "Frame")?;
        let [frame_key] = numbers(&frame_tag, [(b"TransColor", -1)])?;
        let layers = start(&mut xml, "Layers")?;
        let [layer_count, frame_width, frame_height, frame_bits, frame_bits_lower] = numbers(
            &layers,
            [
                (b"Count", 0),
                (b"Width", width as i32),
                (b"Height", height as i32),
                (b"Bpp", bits as i32),
                (b"bpp", -1),
            ],
        )?;
        let frame_bits = if frame_bits_lower > 0 {
            frame_bits_lower
        } else {
            frame_bits
        };
        if !(1..=64).contains(&layer_count) {
            return Err("Invalid or oversized GaleX200 layer count".into());
        }
        if !matches!(frame_bits, 4 | 8 | 16 | 24 | 32) {
            return Err(format!("Unsupported GaleX200 pixel depth {frame_bits}"));
        }
        if frame_width <= 0 || frame_height <= 0 {
            return Err("Invalid GaleX200 frame dimensions".into());
        }
        let (frame_w, frame_h) = (frame_width as u32, frame_height as u32);
        pixel_count(frame_w, frame_h)?;
        let frame_plane = Plane {
            width: frame_w as usize,
            height: frame_h as usize,
            bits: frame_bits as usize,
        };
        let alpha_plane = Plane {
            bits: 8,
            ..frame_plane
        };
        let mut palette = Vec::new();
        let mut pending_layer: Option<(BytesStart<'_>, bool)> = None;
        if frame_plane.bits <= 8 {
            match next_tag(&mut xml)? {
                Event::Start(tag) if tag.name().as_ref() == b"RGB" => {
                    palette = read_palette(&mut xml, 1 << frame_plane.bits)?;
                }
                Event::Empty(tag) if tag.name().as_ref() == b"Layer" => {
                    palette.resize(4 << frame_plane.bits, 0);
                    pending_layer = Some((tag, false));
                }
                Event::Start(tag) if tag.name().as_ref() == b"Layer" => {
                    palette.resize(4 << frame_plane.bits, 0);
                    pending_layer = Some((tag, true));
                }
                _ => return Err("Expected RGB palette or Layer in GaleX200 metadata".into()),
            }
        }
        let target = frame_index == index;
        let need_decode = target || (keep_cache && frame_index < index);
        let mut cached_layers = if keep_cache {
            Vec::with_capacity(layer_count as usize)
        } else {
            Vec::new()
        };
        let mut rgba = target
            .then(|| pixel_count(frame_w, frame_h).map(|pixels| vec![0; pixels * 4]))
            .transpose()?;
        for _ in 0..layer_count {
            let (tag, needs_end) = match pending_layer.take() {
                Some(pair) => pair,
                None => match next_tag(&mut xml)? {
                    Event::Empty(tag) if tag.name().as_ref() == b"Layer" => (tag, false),
                    Event::Start(tag) if tag.name().as_ref() == b"Layer" => (tag, true),
                    _ => return Err("Expected Layer in GaleX200 metadata".into()),
                },
            };
            if needs_end {
                match next_tag(&mut xml)? {
                    Event::End(end) if end.name().as_ref() == b"Layer" => {}
                    _ => return Err("Expected closing Layer tag in GaleX200 metadata".into()),
                }
            }
            let [left, top, visible, trans_key, opacity, alpha_enabled] = numbers(
                &tag,
                [
                    (b"Left", 0),
                    (b"Top", 0),
                    (b"Visible", 1),
                    (b"TransColor", -1),
                    (b"Alpha", 255),
                    (b"AlphaOn", 0),
                ],
            )?;
            let effective_key = if trans_key == -1 { frame_key } else { trans_key };
            let pixels = input.field()?;
            let alpha = input.field()?;
            if need_decode && (!target || visible != 0 || keep_cache) {
                let layer = Layer {
                    left,
                    top,
                    visible: visible != 0,
                    key: effective_key as u32,
                    opacity: u8::try_from(opacity).map_err(|_| "Invalid GaleX200 layer opacity")?,
                    pixels,
                    alpha: if alpha_enabled != 0 { alpha } else { &[] },
                };
                let colors = match header.compression {
                    Compression::Jpeg => super::jpeg_colors(layer.pixels, frame_plane)?,
                    Compression::Raw => frame_plane.unpack(
                        layer.pixels,
                        false,
                        header.tile,
                        header.randomized,
                        key,
                        &cache,
                        &cached_layers,
                        false,
                    )?,
                    Compression::Zlib => frame_plane.unpack(
                        layer.pixels,
                        true,
                        header.tile,
                        header.randomized,
                        key,
                        &cache,
                        &cached_layers,
                        false,
                    )?,
                };
                let alpha_raster = if layer.alpha.is_empty() {
                    None
                } else {
                    Some(alpha_plane.unpack(
                        layer.alpha,
                        !matches!(header.compression, Compression::Raw),
                        header.tile,
                        header.randomized,
                        key,
                        &cache,
                        &cached_layers,
                        true,
                    )?)
                };
                if let (true, Some(rgba), true) = (target, rgba.as_mut(), layer.visible) {
                    paint_layer(
                        frame_plane,
                        header.compression,
                        &palette,
                        &layer,
                        &colors,
                        alpha_raster.as_deref(),
                        rgba,
                        layer_count == 1,
                    );
                }
                if keep_cache {
                    cached_layers.push(CachedLayer {
                        pixels: colors,
                        alpha: alpha_raster,
                    });
                }
            }
        }
        match next_tag(&mut xml)? {
            Event::End(tag) if tag.name().as_ref() == b"Layers" => {}
            _ => return Err("Unexpected content after GaleX200 layers".into()),
        }
        if let Some(rgba) = rgba {
            return Ok(GalImage {
                width: frame_w,
                height: frame_h,
                rgba,
            });
        }
        if keep_cache && frame_index < index {
            let cached = CachedFrame {
                layers: cached_layers,
            };
            cached_bytes += cached.len();
            if cached_bytes > MAX_REFERENCE_CACHE {
                return Err("GaleX200 cross-frame tile cache exceeds the size limit".into());
            }
            cache.push(cached);
        }
        match next_tag(&mut xml)? {
            Event::End(tag) if tag.name().as_ref() == b"Frame" => {}
            _ => return Err("Unexpected content after GaleX200 frame".into()),
        }
    }
    Err("GaleX200 frame table is empty".into())
}

fn read_palette(xml: &mut XmlReader<&[u8]>, entries: usize) -> Result<Vec<u8>, String> {
    let mut hex = String::new();
    loop {
        match xml.read_event().map_err(|error| error.to_string())? {
            Event::Text(text) => {
                let value = std::str::from_utf8(text.as_ref())
                    .map_err(|_| "Invalid GaleX200 RGB palette text")?;
                hex.push_str(value.trim());
            }
            Event::End(tag) if tag.name().as_ref() == b"RGB" => break,
            _ => return Err("Unexpected content in GaleX200 RGB palette".into()),
        }
    }
    let mut palette = vec![0u8; entries * 4];
    let bytes = hex.as_bytes();
    let count = (bytes.len() / 6).min(entries);
    for index in 0..count {
        let slice = &hex[index * 6..index * 6 + 6];
        let r = u8::from_str_radix(&slice[0..2], 16)
            .map_err(|_| "Invalid GaleX200 RGB palette entry")?;
        let g = u8::from_str_radix(&slice[2..4], 16)
            .map_err(|_| "Invalid GaleX200 RGB palette entry")?;
        let b = u8::from_str_radix(&slice[4..6], 16)
            .map_err(|_| "Invalid GaleX200 RGB palette entry")?;
        palette[index * 4..index * 4 + 4].copy_from_slice(&[b, g, r, 0]);
    }
    Ok(palette)
}
