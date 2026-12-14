//! Image selection menus stored by LiveMaker's preview menu editor.
use crate::archive::{key, Result};
use encoding_rs::{Encoding, GBK, SHIFT_JIS, UTF_8};
use roxmltree::{Document, ParsingOptions};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

const MAX_BUTTONS: usize = 1024;
const MAX_XML_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuButton {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub group: i32,
    pub image: Option<String>,
    pub selected_image: Option<String>,
}

pub(crate) fn relative_member(owner: &str, name: &str) -> Result<String> {
    let owner = key(owner)?;
    let mut parts: Vec<&str> = owner.split('/').collect();
    parts.pop();
    let name = name.replace('\\', "/");
    if name.starts_with('/') || name.contains([':', '\0']) {
        return Err("Absolute asset path".into());
    }
    for component in name.split('/') {
        match component {
            "." => (),
            "" => return Err("Empty asset path component".into()),
            ".." => {
                parts.pop().ok_or("Asset outside the game archive")?;
            }
            _ => parts.push(component),
        }
    }
    key(&parts.join("/"))
}

pub(crate) struct Reader<'a>(pub &'a [u8]);
impl<'a> Reader<'a> {
    pub fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let (field, tail) = self
            .0
            .split_at_checked(len)
            .ok_or("Truncated LiveMaker resource")?;
        self.0 = tail;
        Ok(field)
    }
    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn string(&mut self) -> Result<String> {
        let len = self.u32()? as usize;
        if len > 65536 {
            return Err("Oversized LiveMaker resource string".into());
        }
        let bytes = self.take(len)?;
        // Most LiveMaker resources are CP932. Some localized releases (for example
        // Chinese LiveMaker Pro games) store project metadata in GBK while keeping
        // archive paths and scripts in CP932.
        if let Some(value) =
            SHIFT_JIS.decode_without_bom_handling_and_without_replacement(bytes)
        {
            return Ok(value.into_owned());
        }
        encoding_rs::GBK
            .decode_without_bom_handling_and_without_replacement(bytes)
            .map(|value| value.into_owned())
            .ok_or_else(|| "Invalid CP932/GBK resource string".into())
    }
    fn skip_strings(&mut self, count: usize) -> Result<()> {
        for _ in 0..count {
            self.string()?;
        }
        Ok(())
    }
}

/// Coordinates are the top left of the button on the game canvas.
pub fn parse(path: &str, data: &[u8]) -> Result<Vec<MenuButton>> {
    let xml = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    if xml.trim_ascii_start().starts_with(b"<") {
        return parse_xml(path, xml);
    }
    let mut r = Reader(data);
    if r.take(12)? != b"LivePrevMenu" {
        return Err("Unknown LPM signature".into());
    }
    let version = std::str::from_utf8(r.take(3)?)
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .ok_or("Invalid LPM version")?;
    if version < 100 {
        return Err(format!("Unsupported LPM version {version}"));
    }
    r.take(8)?;
    let count = r.u32()? as usize;
    if count > MAX_BUTTONS {
        return Err("Too many LPM buttons".into());
    }
    let mut buttons = Vec::with_capacity(count);
    for _ in 0..count {
        let x = r.u32()? as i32;
        let y = r.u32()? as i32;
        let image = image_path(path, &r.string()?)?;
        r.take(1)?;
        let name = r.string()?;
        let selected_image = image_path(path, &r.string()?)?;
        r.skip_strings(
            2 + usize::from(version > 100)
                + 2 * usize::from(version > 102)
                + 3
                + 2 * usize::from(version > 101),
        )?;
        r.take(8)?;
        r.string()?;
        if version > 103 {
            r.skip_strings(5)?;
            r.take(4)?;
        }
        r.skip_strings(usize::from(version > 104) + usize::from(version > 105))?;
        buttons.push(MenuButton {
            name,
            x,
            y,
            group: 0,
            image,
            selected_image,
        });
    }
    if !r.0.is_empty() {
        return Err("Unexpected trailing LPM bytes".into());
    }
    Ok(buttons)
}

fn image_path(owner: &str, name: &str) -> Result<Option<String>> {
    if name.is_empty() {
        Ok(None)
    } else {
        relative_member(owner, name).map(Some)
    }
}

fn parse_xml(path: &str, data: &[u8]) -> Result<Vec<MenuButton>> {
    if data.len() > MAX_XML_BYTES {
        return Err("Oversized XML LPM".into());
    }
    let xml = decode_xml(data)?;
    let doc = Document::parse_with_options(
        &xml,
        ParsingOptions {
            nodes_limit: 65_536,
            ..ParsingOptions::default()
        },
    )
    .map_err(|err| format!("Invalid XML LPM: {err}"))?;
    let root = doc.root_element();
    if !root.has_tag_name("PrevMenu") {
        return Err("Invalid XML LPM root".into());
    }
    let version = root
        .children()
        .find(|node| node.has_tag_name("Version"))
        .and_then(|node| node.text())
        .ok_or("Missing XML LPM version")?
        .trim();
    let version_num = version
        .parse::<u16>()
        .map_err(|_| format!("Unsupported XML LPM version {version:?}"))?;
    if version_num < 200 {
        return Err(format!("Unsupported XML LPM version {version:?}"));
    }
    let list = root
        .children()
        .find(|node| node.has_tag_name("Button"))
        .ok_or("Missing XML LPM button list")?;
    let mut buttons = Vec::new();
    for item in list.children().filter(|node| node.has_tag_name("Item")) {
        if buttons.len() == MAX_BUTTONS {
            return Err("Too many LPM buttons".into());
        }
        let field = |name| {
            item.children()
                .find(|node| node.has_tag_name(name))
                .and_then(|node| node.text())
                .unwrap_or_default()
        };
        // Invisible hotspots may omit coordinates; LiveMaker treats them as 0.
        let position = |axis| match field(axis).trim() {
            "" => Ok(0),
            text => text
                .parse::<i32>()
                .map_err(|_| format!("Invalid XML LPM button {axis}")),
        };
        let name = field("Name");
        if name.is_empty() {
            return Err("Missing XML LPM button name".into());
        }
        buttons.push(MenuButton {
            name: name.to_owned(),
            x: position("Left")?,
            y: position("Top")?,
            group: match field("Group").trim() {
                "" => 0,
                group => group.parse().map_err(|_| "Invalid XML LPM button group")?,
            },
            image: image_path(path, field("Path"))?,
            selected_image: image_path(path, field("InImagePath"))?,
        });
    }
    Ok(buttons)
}

fn decode_xml(data: &[u8]) -> Result<Cow<'_, str>> {
    let mut encoding = UTF_8;
    if let Some(declaration) = data
        .strip_prefix(b"<?xml")
        .filter(|tail| tail.first().is_some_and(u8::is_ascii_whitespace))
    {
        let end = declaration
            .windows(2)
            .position(|pair| pair == b"?>")
            .ok_or("Unclosed XML LPM declaration")?;
        let declaration =
            std::str::from_utf8(&declaration[..end]).map_err(|_| "Invalid XML LPM declaration")?;
        if let Some((_, attribute)) = declaration.split_once("encoding") {
            let attribute = attribute
                .trim_start()
                .strip_prefix('=')
                .ok_or("Invalid XML LPM encoding attribute")?
                .trim_start();
            let quote = attribute
                .chars()
                .next()
                .filter(|ch| matches!(ch, '\'' | '"'))
                .ok_or("Invalid XML LPM encoding attribute")?;
            let (label, _) = attribute[1..]
                .split_once(quote)
                .ok_or("Invalid XML LPM encoding attribute")?;
            encoding = Encoding::for_label(label.as_bytes())
                .filter(|encoding| *encoding == UTF_8 || *encoding == SHIFT_JIS || *encoding == GBK)
                .ok_or("Unsupported XML LPM encoding")?;
        }
    }
    if let Some(decoded) = encoding.decode_without_bom_handling_and_without_replacement(data) {
        return Ok(decoded);
    }
    if encoding == SHIFT_JIS {
        if let Some(decoded) = GBK.decode_without_bom_handling_and_without_replacement(data) {
            return Ok(decoded);
        }
    }
    Err("Invalid XML LPM text encoding".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_menu_strings_fall_back_to_gbk() {
        // 0xFD 0x40 is a valid GBK pair but an invalid CP932 sequence.
        let encoded = [0xfd, 0x40];
        let mut data = (encoded.len() as u32).to_le_bytes().to_vec();
        data.extend_from_slice(&encoded);
        let mut reader = Reader(&data);
        let expected = encoding_rs::GBK
            .decode_without_bom_handling_and_without_replacement(&encoded)
            .unwrap()
            .into_owned();
        assert_eq!(reader.string().unwrap(), expected);
    }

    #[test]
    fn xml_title_menu_reads_shift_jis_images_and_ordered_buttons() {
        let xml = r#"<?xml version="1.0" encoding="Shift_JIS" ?>
<PrevMenu>
    <Version>200</Version><BGFile>design-preview.gal</BGFile>
    <Button>
        <Item><Name>開始</Name><Left>30</Left><Top>90</Top>
            <Path>開始.gal</Path><InImagePath>選択.gal</InImagePath></Item>
        <Item><Name>Menu &amp; settings</Name><Left>30</Left><Top>120</Top>
            <Path>options.gal</Path></Item>
    </Button>
</PrevMenu>"#;
        let (data, _, errors) = SHIFT_JIS.encode(xml);
        assert!(!errors);
        let buttons = parse("gfx/ui/menu.lpm", &data).unwrap();
        assert_eq!(buttons.len(), 2);
        assert_eq!(buttons[0].name, "開始");
        assert_eq!((buttons[0].x, buttons[0].y), (30, 90));
        assert_eq!(buttons[0].image.as_deref(), Some("gfx/ui/開始.gal"));
        assert_eq!(
            buttons[0].selected_image.as_deref(),
            Some("gfx/ui/選択.gal")
        );
        assert_eq!(buttons[1].name, "Menu & settings");
        assert_eq!((buttons[1].x, buttons[1].y), (30, 120));
        assert_eq!(buttons[1].selected_image, None);
    }

    #[test]
    fn xml_hotspot_uses_coordinates_and_a_relative_asset_path() {
        let xml = "\u{feff}<?xml version='1.0' encoding = 'UTF-8'?>\n\
            <PrevMenu><Version>200</Version><Button><Item>\
            <Name>鍵</Name><Left>-12</Left><Top>156</Top>\
            <Path>..\\ui\\marker.gal</Path></Item></Button></PrevMenu>";
        let buttons = parse("gfx/scenes/hotspots.lpm", xml.as_bytes()).unwrap();
        assert_eq!(buttons.len(), 1);
        assert_eq!(buttons[0].name, "鍵");
        assert_eq!((buttons[0].x, buttons[0].y), (-12, 156));
        assert_eq!(buttons[0].image.as_deref(), Some("gfx/ui/marker.gal"));
        assert!(parse("hotspots.lpm", xml.as_bytes()).is_err());
        assert!(parse("gfx/scenes/hotspots.lpm", &xml.as_bytes()[..xml.len() - 1]).is_err());
    }

    #[test]
    fn xml_hotspots_without_coordinates_default_to_zero() {
        let xml = "<?xml version='1.0' encoding='UTF-8'?>\
            <PrevMenu><Version>200</Version><Button>\
            <Item><Name>15</Name><Group>0</Group></Item>\
            <Item><Name>16</Name><Left>8</Left><Top>9</Top></Item>\
            </Button></PrevMenu>";
        let buttons = parse("map.lpm", xml.as_bytes()).unwrap();
        assert_eq!(buttons.len(), 2);
        assert_eq!(buttons[0].name, "15");
        assert_eq!((buttons[0].x, buttons[0].y), (0, 0));
        assert_eq!(buttons[0].image, None);
        assert_eq!((buttons[1].x, buttons[1].y), (8, 9));
    }

    #[test]
    fn xml_menu_disallows_doctype_entities() {
        let xml = b"<!DOCTYPE PrevMenu [<!ENTITY version '200'>]>\
            <PrevMenu><Version>&version;</Version><Button/></PrevMenu>";
        assert!(parse("menu.lpm", xml).is_err());
    }
}
