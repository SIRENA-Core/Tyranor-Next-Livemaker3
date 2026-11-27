//! LiveMaker 3 project bootstrap and initial system variables.
use crate::archive::{key, Result};
use crate::menu::Reader;

pub enum ProjectValue {
    Int(i32),
    Float(f64),
    Flag(bool),
    String(String),
}

pub struct Project {
    pub title: String,
    pub entry: String,
    pub width: i32,
    pub height: i32,
    pub settings: Vec<(String, ProjectValue)>,
}

impl Project {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut r = Reader(data);
        let version = r.u32()?;
        if version != 117 {
            return Err(format!("Unsupported live.lpb version {version}"));
        }
        let title = r.string()?;
        let width = r.u32()? as i32;
        let height = r.u32()? as i32;
        r.take(8)?;
        let entry = key(&r.string()?)?;
        if !entry.ends_with(".lsb") {
            return Err("Invalid project entry script".into());
        }
        r.string()?; // Exit page
        r.string()?; // Source project folder
        r.take(6)?;
        r.string()?; // Audio filename extensions
        r.take(3)?;
        r.string()?; // Disc prompt
        r.string()?; // Exit prompt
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
                2 => {
                    let x = r.take(10)?;
                    let mantissa = u64::from_le_bytes(x[..8].try_into().unwrap());
                    let exponent = u16::from_le_bytes(x[8..].try_into().unwrap());
                    let sign = if exponent & 0x8000 == 0 { 1.0 } else { -1.0 };
                    ProjectValue::Float(
                        sign * (mantissa as f64 / 2f64.powi(63))
                            * 2f64.powi(i32::from(exponent & 0x7fff) - 16383),
                    )
                }
                3 => ProjectValue::Flag(r.take(1)?[0] != 0),
                4 => ProjectValue::String(r.string()?),
                _ => return Err(format!("Unsupported project variable type {kind}")),
            };
            settings.push((name, value));
        }
        Ok(Self {
            title,
            entry,
            width,
            height,
            settings,
        })
    }
}
