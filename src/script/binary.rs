use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use encoding_rs::SHIFT_JIS;

use super::expression::{Expression, Operand, Operation, Value};
use super::{fail, ScriptError};

const MAX_COMMANDS: usize = 200_000;
const MAX_EXPRESSIONS: usize = 100_000;
const MAX_WORDS: usize = 500_000;
const MAX_STRING_BYTES: usize = 1_048_576;

#[derive(Debug)]
pub struct Program {
    pub version: u32,
    pub flags: u8,
    pub(super) instructions: Vec<Instruction>,
    pub(super) labels: HashMap<u32, usize>,
}

impl Program {
    pub fn parse(bytes: &[u8]) -> Result<Self, ScriptError> {
        let mut input = Reader::new(bytes);
        let version = input.u32()?;
        if version != 117 {
            return Err(input.error(format!("unsupported LSB version {version}")));
        }
        let flags = input.byte()?;
        let rows = input.u32()? as usize;
        let width = input.u32()? as usize;
        let table_size = rows
            .checked_mul(width)
            .ok_or_else(|| input.error("invalid property table size"))?;
        let table = input.take(table_size)?;
        let count = input.count(11, MAX_COMMANDS)?;
        let mut instructions = Vec::with_capacity(count);
        let mut labels = HashMap::new();
        for index in 0..count {
            let offset = input.offset;
            let opcode = input.byte()?;
            let indent = input.u32()?;
            let muted = input.byte()? != 0;
            let not_update = input.byte()? != 0;
            let line = input.u32()?;
            let command = input.command(opcode, table, rows, width).map_err(|err| {
                fail(format!(
                    "line {line}, opcode {opcode:#04x}, record at {offset:#x}: {err}"
                ))
            })?;
            if matches!(command, Command::Label(_)) && labels.insert(line, index).is_some() {
                return Err(input.error(format!("duplicate label line {line}")));
            }
            instructions.push(Instruction {
                opcode,
                indent,
                muted,
                not_update,
                line,
                command,
            });
        }
        input.end()?;
        Ok(Self {
            version,
            flags,
            instructions,
            labels,
        })
    }

    pub fn command_count(&self) -> usize {
        self.instructions.len()
    }

    pub fn opcodes(&self) -> impl Iterator<Item = (u32, u8)> + '_ {
        self.instructions
            .iter()
            .map(|item| (item.line, item.opcode))
    }

    pub fn labels(&self) -> impl Iterator<Item = (u32, &str)> + '_ {
        self.instructions
            .iter()
            .filter_map(|item| match &item.command {
                Command::Label(name) => Some((item.line, name.as_str())),
                _ => None,
            })
    }
}

#[derive(Debug)]
pub(super) struct Instruction {
    pub opcode: u8,
    pub indent: u32,
    pub muted: bool,
    pub not_update: bool,
    pub line: u32,
    pub command: Command,
}

pub(super) type Properties = BTreeMap<usize, Expression>;

#[derive(Clone, Debug)]
pub(super) struct Target {
    pub path: String,
    pub line: u32,
}

#[derive(Debug)]
pub(super) enum Command {
    If(Expression),
    ElseIf(Expression),
    Else,
    Label(String),
    Jump(Target, Expression),
    Call {
        target: Target,
        result: String,
        condition: Expression,
        params: Vec<Expression>,
    },
    Exit(Expression),
    Wait {
        condition: Expression,
        time: Expression,
        stop_event: Expression,
    },
    Box(Properties),
    Image(Properties),
    MessageBox(Properties),
    Timer(Properties),
    PropertyMotion {
        name: Expression,
        target: Expression,
        property: Expression,
        value: Expression,
        time: Expression,
        move_type: Expression,
        paused: Expression,
    },
    Cinema(Properties),
    Sound(Properties),
    Scrollbar(Properties),
    MediaPlay(Expression),
    MovieStop {
        target: Expression,
        time: Expression,
        wait: Expression,
        stop_event: Expression,
    },
    Flip {
        wipe: Expression,
        time: Expression,
        reverse: Expression,
        act: Expression,
        targets: Vec<Expression>,
        delete: Expression,
        params: [Expression; 2],
        source: Expression,
        stop_event: Expression,
        difference_only: Expression,
    },
    Calc(Expression),
    Declare {
        name: String,
        kind: u8,
        initial: Expression,
        scope: u8,
    },
    RemoveVariable(String),
    GetProperty {
        name: Expression,
        property: Expression,
        result: String,
    },
    SetProperty {
        name: Expression,
        property: Expression,
        value: Expression,
    },
    DeleteObject(Expression),
    Text {
        text: Vec<Word>,
        target: Expression,
        history: Expression,
        wait: Expression,
        stop_event: Expression,
    },
    Caption(Properties),
    Button(Properties),
    Edit(Properties),
    Tile(Properties),
    Menu(Properties),
    PreviewMenu(Properties),
    CloseMenu(Expression),
    While(Expression),
    WhileLoop(Expression),
    Break(Expression),
    Continue(Expression),
    FormatHistory(Expression, Expression),
    ClearHistory,
    Cabinet(Properties, Expression, Vec<Expression>),
    Comment,
    ClearText(Expression),
    Terminate,
    Unsupported,
}

#[derive(Debug)]
pub(super) enum Word {
    Text(String),
    Variable(String),
    Line,
    Page,
    Pause,
    Clear,
    Conditional(Arc<str>, Box<Word>),
    Event(String),
    Unsupported(&'static str),
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn error(&self, message: impl std::fmt::Display) -> ScriptError {
        fail(format!("{message} at byte {:#x}", self.offset))
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ScriptError> {
        let result = self
            .bytes
            .get(self.offset..)
            .and_then(|tail| tail.get(..len))
            .ok_or_else(|| self.error(format!("truncated LSB (need {len} bytes)")))?;
        self.offset += len;
        Ok(result)
    }

    fn end(&self) -> Result<(), ScriptError> {
        if self.offset != self.bytes.len() {
            return Err(self.error(format!("{} trailing bytes", self.bytes.len() - self.offset)));
        }
        Ok(())
    }

    fn byte(&mut self) -> Result<u8, ScriptError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, ScriptError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn count(&mut self, min_item_size: usize, maximum: usize) -> Result<usize, ScriptError> {
        let count = self.u32()? as usize;
        if count > maximum || count > (self.bytes.len() - self.offset) / min_item_size {
            return Err(self.error(format!("invalid array count {count}")));
        }
        Ok(count)
    }

    fn decode(&self, bytes: &[u8]) -> Result<String, ScriptError> {
        SHIFT_JIS
            .decode_without_bom_handling_and_without_replacement(bytes)
            .map(|value| value.into_owned())
            .ok_or_else(|| self.error("invalid Windows-932 string"))
    }

    fn string(&mut self) -> Result<String, ScriptError> {
        let len = self.u32()? as usize;
        if len > MAX_STRING_BYTES {
            return Err(self.error(format!("string exceeds {MAX_STRING_BYTES} bytes")));
        }
        let bytes = self.take(len)?;
        self.decode(bytes)
    }

    fn discard_string(&mut self) -> Result<(), ScriptError> {
        let len = self.u32()? as usize;
        self.take(len)?;
        Ok(())
    }

    fn operand(&mut self) -> Result<Operand, ScriptError> {
        let value = match self.byte()? {
            0 => return self.string().map(Operand::Variable),
            1 => Value::Int(self.u32()? as i32),
            2 => {
                let bytes = self.take(10)?;
                let significand = u64::from_le_bytes(bytes[..8].try_into().unwrap());
                let sign_exp = u16::from_le_bytes(bytes[8..].try_into().unwrap());
                let sign = if sign_exp & 0x8000 == 0 { 1.0 } else { -1.0 };
                let exp = sign_exp & 0x7fff;
                let value = match exp {
                    0x7fff if significand == 1 << 63 => f64::INFINITY,
                    0x7fff => f64::NAN,
                    0 => 0.0,
                    _ => (significand as f64 / (1u64 << 63) as f64) * 2f64.powi(exp as i32 - 16383),
                };
                Value::Float(sign * value)
            }
            3 => Value::Flag(self.byte()? != 0),
            4 => Value::Str(self.string()?),
            other => return Err(self.error(format!("unknown operand type {other:#04x}"))),
        };
        Ok(Operand::Literal(value))
    }

    fn expression(&mut self) -> Result<Expression, ScriptError> {
        let count = self.count(9, MAX_EXPRESSIONS)?;
        let mut operations = Vec::with_capacity(count);
        for _ in 0..count {
            let opcode = self.byte()?;
            if opcode > 0x14 {
                return Err(self.error(format!("unknown expression opcode {opcode:#04x}")));
            }
            let destination = self.string()?;
            let arity = self.count(2, 1024)?;
            let function = if opcode == 0x0b {
                Some(self.byte()?)
            } else {
                None
            };
            let args = (0..arity)
                .map(|_| self.operand())
                .collect::<Result<_, _>>()?;
            operations.push(Operation {
                opcode,
                destination,
                function,
                args,
            });
        }
        Ok(Expression(operations))
    }

    fn expressions(&mut self) -> Result<Vec<Expression>, ScriptError> {
        let count = self.count(4, 4096)?;
        (0..count).map(|_| self.expression()).collect()
    }

    fn properties(
        &mut self,
        opcode: u8,
        table: &[u8],
        rows: usize,
        width: usize,
    ) -> Result<Properties, ScriptError> {
        if usize::from(opcode) >= rows {
            return Err(self.error(format!("missing property table row for opcode {opcode}")));
        }
        let start = usize::from(opcode) * width;
        let mut properties = BTreeMap::new();
        for (position, flags) in table[start..start + width].iter().enumerate() {
            for bit in 0..8 {
                if flags & (1 << bit) != 0 {
                    properties.insert(position * 8 + bit + 1, self.expression()?);
                }
            }
        }
        Ok(properties)
    }

    fn target(&mut self) -> Result<Target, ScriptError> {
        Ok(Target {
            path: self.string()?,
            line: self.u32()?,
        })
    }

    fn command(
        &mut self,
        opcode: u8,
        table: &[u8],
        rows: usize,
        width: usize,
    ) -> Result<Command, ScriptError> {
        Ok(match opcode {
            0 => Command::If(self.expression()?),
            1 => Command::ElseIf(self.expression()?),
            2 => Command::Else,
            3 => Command::Label(self.string()?),
            4 => Command::Jump(self.target()?, self.expression()?),
            5 => Command::Call {
                target: self.target()?,
                result: self.string()?,
                condition: self.expression()?,
                params: self.expressions()?,
            },
            6 => Command::Exit(self.expression()?),
            7 => Command::Wait {
                condition: self.expression()?,
                time: self.expression()?,
                stop_event: self.expression()?,
            },
            8 => Command::Box(self.properties(opcode, table, rows, width)?),
            9 => Command::Image(self.properties(opcode, table, rows, width)?),
            10 => Command::MessageBox(self.properties(opcode, table, rows, width)?),
            11 => Command::Timer(self.properties(opcode, table, rows, width)?),
            13 => Command::Flip {
                wipe: self.expression()?,
                time: self.expression()?,
                reverse: self.expression()?,
                act: self.expression()?,
                targets: self.expressions()?,
                delete: self.expression()?,
                params: [self.expression()?, self.expression()?],
                source: self.expression()?,
                stop_event: self.expression()?,
                difference_only: self.expression()?,
            },
            14 => Command::Calc(self.expression()?),
            15 => Command::Declare {
                name: self.string()?,
                kind: self.byte()?,
                initial: self.expression()?,
                scope: self.byte()?,
            },
            16 => Command::RemoveVariable(self.string()?),
            17 => Command::GetProperty {
                name: self.expression()?,
                property: self.expression()?,
                result: self.string()?,
            },
            18 => Command::SetProperty {
                name: self.expression()?,
                property: self.expression()?,
                value: self.expression()?,
            },
            19 => Command::DeleteObject(self.expression()?),
            20 => {
                let length = self.u32()? as usize;
                Command::Text {
                    text: Reader::new(self.take(length)?).words()?,
                    target: self.expression()?,
                    history: self.expression()?,
                    wait: self.expression()?,
                    stop_event: self.expression()?,
                }
            }
            21 => Command::MovieStop {
                target: self.expression()?,
                time: self.expression()?,
                wait: self.expression()?,
                stop_event: self.expression()?,
            },
            22 => Command::ClearHistory,
            23 => Command::Cinema(self.properties(opcode, table, rows, width)?),
            24 => Command::Caption(self.properties(opcode, table, rows, width)?),
            25 => Command::Menu(self.properties(opcode, table, rows, width)?),
            26 => Command::CloseMenu(self.expression()?),
            27 => {
                self.discard_string()?;
                Command::Comment
            }
            28 => Command::ClearText(self.expression()?),
            29 => self.unsupported_expressions(5)?,
            30 => Command::Button(self.properties(opcode, table, rows, width)?),
            31 | 33 | 34 | 35 => {
                let expression = self.expression()?;
                // Compiled offsets are based on SDK record indices. The interpreter
                // resolves loops from their serialized structure.
                self.u32()?;
                match opcode {
                    31 => Command::While(expression),
                    33 => Command::WhileLoop(expression),
                    34 => Command::Break(expression),
                    _ => Command::Continue(expression),
                }
            }
            32 => Command::Calc(self.expression()?),
            38 => {
                self.expression()?;
                self.discard_string()?;
                self.u32()?;
                self.unsupported_expressions(1)?
            }
            39 => self.unsupported_expressions(1)?,
            40 | 41 => {
                self.target()?;
                self.byte()?;
                Command::Unsupported
            }
            42 => Command::Sound(self.properties(opcode, table, rows, width)?),
            43 => Command::Edit(self.properties(opcode, table, rows, width)?),
            45 => Command::Terminate,
            50 => Command::Tile(self.properties(opcode, table, rows, width)?),
            52 => Command::Scrollbar(self.properties(opcode, table, rows, width)?),
            55 => Command::MediaPlay(self.expression()?),
            56 => Command::PreviewMenu(self.properties(opcode, table, rows, width)?),
            57 => Command::PropertyMotion {
                name: self.expression()?,
                target: self.expression()?,
                property: self.expression()?,
                value: self.expression()?,
                time: self.expression()?,
                move_type: self.expression()?,
                paused: self.expression()?,
            },
            58 => Command::FormatHistory(self.expression()?, self.expression()?),
            59 | 60 => Command::Cabinet(
                self.properties(opcode, table, rows, width)?,
                self.expression()?,
                self.expressions()?,
            ),
            // Component instructions share the property table even where their behavior
            // is outside this player. Keeping record boundaries allows branch-over.
            12 | 36 | 37 | 44 | 48..=49 | 51 | 53..=54 => {
                self.properties(opcode, table, rows, width)?;
                Command::Unsupported
            }
            46 | 47 | 61..=63 => Command::Unsupported,
            _ => return Err(self.error(format!("unsupported LSB opcode {opcode:#04x}"))),
        })
    }

    fn unsupported_expressions(&mut self, count: usize) -> Result<Command, ScriptError> {
        for _ in 0..count {
            self.expression()?;
        }
        Ok(Command::Unsupported)
    }

    fn words(&mut self) -> Result<Vec<Word>, ScriptError> {
        if self.take(6)? != b"TpWord" {
            return Err(self.error("invalid TpWord signature"));
        }
        let version = self.take(3)?;
        if !matches!(version, b"104" | b"105") {
            return Err(self.error(format!(
                "unsupported TpWord version {:?}",
                String::from_utf8_lossy(version)
            )));
        }
        let new_links = version == b"105";
        for _ in 0..self.count(38, MAX_WORDS)? {
            self.take(22)?;
            self.discard_string()?;
            self.discard_string()?;
            self.take(8)?;
        }
        let condition_count = self.count(8, MAX_WORDS)?;
        let mut conditions = Vec::with_capacity(condition_count);
        for _ in 0..condition_count {
            self.u32()?;
            conditions.push(Arc::<str>::from(self.string()?));
        }
        let mut links = Vec::new();
        if new_links {
            for _ in 0..self.count(12, MAX_WORDS)? {
                self.u32()?;
                links.push(!self.string()?.is_empty());
                self.discard_string()?;
            }
        }
        let count = self.count(5, MAX_WORDS)?;
        let mut words = Vec::new();
        let mut run = String::new();
        for _ in 0..count {
            let kind = self.byte()?;
            let condition = self.u32()? as i32;
            let word = match kind {
                1 => {
                    let linked = if new_links {
                        links.get(self.u32()? as usize).copied().unwrap_or(false)
                    } else {
                        !self.string()?.is_empty()
                    };
                    self.u32()?; // text speed
                    let ch = u16::from_le_bytes(self.take(2)?.try_into().unwrap()).to_be_bytes();
                    let width = if ch[0] == 0 { 1 } else { 0 };
                    let piece = self.decode(&ch[width..])?;
                    self.u32()?; // decorator index
                    if linked {
                        Word::Unsupported("interactive text link")
                    } else {
                        Word::Text(piece)
                    }
                }
                2 => {
                    self.byte()?;
                    if new_links {
                        self.take(9)?;
                    }
                    continue;
                }
                3 => match self.byte()? {
                    0 => Word::Line,
                    1 => Word::Page,
                    2 => Word::Pause,
                    3 => Word::Clear,
                    other => return Err(self.error(format!("unknown TpWord break type {other}"))),
                },
                4 | 5 => continue,
                6 => Word::Event(self.string()?),
                7 | 10 => {
                    self.take(8)?;
                    if new_links {
                        self.u32()?;
                    } else {
                        self.discard_string()?;
                    }
                    let variable = self.string()?;
                    Word::Variable(variable)
                }
                9 => {
                    if new_links {
                        self.u32()?;
                    } else {
                        self.discard_string()?;
                    }
                    self.u32()?;
                    self.discard_string()?;
                    self.byte()?;
                    self.discard_string()?;
                    if new_links {
                        self.take(16)?;
                        self.discard_string()?;
                    }
                    Word::Unsupported("inline image")
                }
                other => return Err(self.error(format!("unsupported TpWord glyph {other:#04x}"))),
            };
            if let Some(target) = conditions
                .get(condition as usize)
                .filter(|target| !target.is_empty())
            {
                if !run.is_empty() {
                    words.push(Word::Text(std::mem::take(&mut run)));
                }
                words.push(Word::Conditional(Arc::clone(target), Box::new(word)));
            } else if let Word::Text(piece) = word {
                run.push_str(&piece);
            } else {
                if !run.is_empty() {
                    words.push(Word::Text(std::mem::take(&mut run)));
                }
                words.push(word);
            }
        }
        if !run.is_empty() {
            words.push(Word::Text(run));
        }
        self.end()?;
        Ok(words)
    }
}
