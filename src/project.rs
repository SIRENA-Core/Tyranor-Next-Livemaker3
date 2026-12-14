//! LiveMaker 2/3 project bootstrap (`live.lpb`) and initial system variables.
use crate::archive::{key, Result};
use crate::menu::Reader;

pub const MIN_LPB_VERSION: u32 = 103;
pub const MAX_LPB_VERSION: u32 = 117;

pub enum ProjectValue {
    Int(i32),
    Float(f64),
    Flag(bool),
    String(String),
}

pub struct Project {
    pub version: u32,
    pub title: String,
    pub entry: String,
    pub exit_lsb: Option<String>,
    pub audio_formats: String,
    pub insert_disk_prompt: String,
    pub exit_prompt: String,
    pub width: i32,
    pub height: i32,
    pub settings: Vec<(String, ProjectValue)>,
}

/// Decodes an 80-bit x87 little-endian extended precision float into `f64`,
/// handling zero, subnormals, infinities, and NaN cleanly.
pub(crate) fn decode_extended_float(bytes: &[u8]) -> f64 {
    let mantissa = u64::from_le_bytes(bytes[..8].try_into().unwrap());
    let raw_exp = u16::from_le_bytes(bytes[8..10].try_into().unwrap());
    let sign: f64 = if raw_exp & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exp = raw_exp & 0x7fff;
    if exp == 0 {
        if mantissa == 0 {
            return if sign.is_sign_negative() { -0.0 } else { 0.0 };
        }
        // Subnormal 80-bit value: significand * 2^-16382 (underflows to +-0.0 in f64).
        return sign * (mantissa as f64 / 2f64.powi(63)) * 2f64.powi(-16382);
    }
    if exp == 0x7fff {
        // Explicit integer bit is bit 63; fraction is bits 0..62.
        if (mantissa & 0x7fff_ffff_ffff_ffff) == 0 {
            return sign * f64::INFINITY;
        }
        return f64::NAN;
    }
    sign * (mantissa as f64 / 2f64.powi(63)) * 2f64.powi(i32::from(exp) - 16383)
}

impl Project {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut r = Reader(data);
        let version = r.u32()?;
        if !(MIN_LPB_VERSION..=MAX_LPB_VERSION).contains(&version) {
            return Err(format!("Unsupported live.lpb version {version}"));
        }
        let title = r.string()?;
        let width = r.u32()? as i32;
        let height = r.u32()? as i32;
        r.take(8)?; // unk2
        let entry = key(&r.string()?)?;
        if !entry.ends_with(".lsb") {
            return Err("Invalid project entry script".into());
        }
        let exit_lsb = if version > 0x6D {
            let raw = r.string()?;
            if raw.is_empty() {
                None
            } else {
                Some(key(&raw).unwrap_or(raw))
            }
        } else {
            None
        };
        r.string()?; // Source project folder (project_dir)
        r.take(4)?; // unk3
        r.take(1)?; // bool1
        if version >= 0x6A {
            r.take(1)?; // bool2
        }
        let audio_formats = if version >= 0x6D {
            r.string()?
        } else {
            ".wav.wma.ogg.mid.mp3".to_owned()
        };
        if version >= 0x71 {
            r.take(1)?; // bool3
        }
        if version >= 0x72 {
            r.take(1)?; // bool4
        }
        if version >= 0x74 {
            r.take(1)?; // bool5
        }
        let insert_disk_prompt = r.string()?;
        let exit_prompt = r.string()?;
        let count = r.u32()?;
        if count > 16384 {
            return Err("Excessive number of project variables".into());
        }
        let mut settings = Vec::new();
        for _ in 0..count {
            let kind = r.take(1)?[0];
            let name = r.string()?;
            let value = match kind {
                1 => ProjectValue::Int(r.u32()? as i32),
                2 => ProjectValue::Float(decode_extended_float(r.take(10)?)),
                3 => ProjectValue::Flag(r.take(1)?[0] != 0),
                4 => ProjectValue::String(r.string()?),
                _ => return Err(format!("Unsupported project variable type {kind}")),
            };
            settings.push((name, value));
        }
        Ok(Self {
            version,
            title,
            entry,
            exit_lsb,
            audio_formats,
            insert_disk_prompt,
            exit_prompt,
            width,
            height,
            settings,
        })
    }
}
