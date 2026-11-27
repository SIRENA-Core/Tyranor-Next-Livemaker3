use super::{pixel_count, unpack_bytes, Compression, Frame, GalImage, Layer, Plane, Reader};
use encoding_rs::SHIFT_JIS;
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
    let (text, had_errors) = SHIFT_JIS.decode_without_bom_handling(&xml);
    if had_errors {
        return Err("Invalid GaleX200 metadata encoding".into());
    }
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
    for attr in tag.attributes() {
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

pub(super) fn dimensions(mut input: Reader<'_>) -> Result<(u32, u32), String> {
    let metadata = metadata(&mut input)?;
    canvas(&start(&mut xml_reader(&metadata), "Frames")?)
}

pub(super) fn decode(mut input: Reader<'_>) -> Result<GalImage, String> {
    let metadata = metadata(&mut input)?;
    let mut xml = xml_reader(&metadata);
    let root = start(&mut xml, "Frames")?;
    let (width, height) = canvas(&root)?;
    let [bits, frames, randomized, compression, tile_width, tile_height] = numbers(
        &root,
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
    if randomized != 0 {
        return Err("Randomized GaleX200 tiles are unsupported".into());
    }
    if bits != 24 {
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

    // The LiveMaker writer can emit two Count attributes on Frame.
    // Frame attributes are unnecessary for displaying the first frame.
    start(&mut xml, "Frame")?;
    let layers = start(&mut xml, "Layers")?;
    let [layer_count, frame_width, frame_height, frame_bits] = numbers(
        &layers,
        [
            (b"Count", 0),
            (b"Width", width as i32),
            (b"Height", height as i32),
            (b"Bpp", bits),
        ],
    )?;
    if !(1..=64).contains(&layer_count) {
        return Err("Invalid or oversized GaleX200 layer count".into());
    }
    if (frame_width, frame_height, frame_bits) != (width as i32, height as i32, bits) {
        return Err("GaleX200 frame dimensions or pixel depth differ from the canvas".into());
    }
    let frame = Frame {
        plane: Plane {
            width: width as usize,
            height: height as usize,
            bits: bits as usize,
        },
        palette: &[],
        tile,
        compression,
    };
    let mut rgba = vec![0; pixel_count(width, height)? * 4];
    for _ in 0..layer_count {
        let tag = match next_tag(&mut xml)? {
            Event::Empty(tag) if tag.name().as_ref() == b"Layer" => tag,
            _ => return Err("Expected Layer in GaleX200 metadata".into()),
        };
        let [left, top, visible, key, opacity, alpha_enabled] = numbers(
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
        let pixels = input.field()?;
        let alpha = input.field()?;
        if visible != 0 {
            let layer = Layer {
                left,
                top,
                visible: true,
                key: key as u32,
                opacity: u8::try_from(opacity).map_err(|_| "Invalid GaleX200 layer opacity")?,
                pixels,
                alpha: if alpha_enabled != 0 { alpha } else { &[] },
            };
            frame.paint(layer, &mut rgba, layer_count == 1)?;
        }
    }
    match next_tag(&mut xml)? {
        Event::End(tag) if tag.name().as_ref() == b"Layers" => {}
        _ => return Err("Unexpected content after GaleX200 layers".into()),
    }
    Ok(GalImage {
        width,
        height,
        rgba,
    })
}
