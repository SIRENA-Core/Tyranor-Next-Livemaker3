use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use encoding_rs::{GBK, SHIFT_JIS};

use super::expression::{Expression, Operand, Operation, Value};
use super::{fail, ScriptError};
use crate::project::{decode_extended_float, MAX_LPB_VERSION, MIN_LPB_VERSION};

const MIN_LSB_VERSION: u32 = MIN_LPB_VERSION;
const MAX_LSB_VERSION: u32 = MAX_LPB_VERSION;

const MAX_COMMANDS: usize = 200_000;
const MAX_EXPRESSIONS: usize = 100_000;
const MAX_WORDS: usize = 500_000;
const MAX_STRING_BYTES: usize = 1_048_576;
const MAX_WARNINGS: usize = 64;
/// Highest property id defined by LiveMaker 3 (PR_PADDING_RIGHT).
const MAX_PROPERTY: usize = 0xad;

#[derive(Debug)]
pub struct Program {
    pub version: u32,
    pub flags: u8,
    pub(super) instructions: Vec<Instruction>,
    pub(super) labels: HashMap<u32, usize>,
    /// Stable parse-time diagnostics (no timestamps) surfaced through `Scene::warnings`.
    pub(super) warnings: Vec<String>,
}

impl Program {
    pub fn parse(bytes: &[u8]) -> Result<Self, ScriptError> {
        let mut input = Reader::new(bytes);
        let version = input.u32()?;
        if !(MIN_LSB_VERSION..=MAX_LSB_VERSION).contains(&version) {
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
            let command = input
                .command(version, opcode, table, rows, width)
                .map_err(|err| {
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
            warnings: input.warnings,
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

    /// Deterministic parse diagnostics (unknown glyphs, undefined property ids).
    pub fn warnings(&self) -> impl Iterator<Item = &str> + '_ {
        self.warnings.iter().map(String::as_str)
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
    Movie(Properties),
    Particle(Properties),
    Fire(Properties),
    MapImg(Properties),
    Wave(Properties),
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
    CgCaption(Properties),
    Memo(Properties),
    Slider(Properties),
    Gauge(Properties),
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
    CallHist {
        target: Expression,
        index: Expression,
        count: Expression,
        cut_break: Expression,
        format_name: Expression,
    },
    ClrRead,
    Cabinet(Properties, Expression, Vec<Expression>),
    Comment,
    ClearText(Expression),
    /// Original save slot write (0x26): slot number, save-page/label, caption.
    /// The interpreter has no persistent save data; the request is handed to the
    /// host on the next scene while the VM stays deterministic.
    GameSave {
        slot: Expression,
        page: String,
        label: u32,
        caption: Expression,
    },
    /// Original save slot load (0x27).
    GameLoad(Expression),
    Terminate,
    /// A parsed instruction with no runtime behavior. The reason is shown once.
    #[cfg_attr(not(test), allow(dead_code))]
    Ignored(&'static str),
    /// Compiler directive (IFDEF/IFNDEF/ENDIF): parsed and silently skipped.
    Directive,
    /// PCReset (0x28) / Reset (0x29): jump to a page, optionally clearing state.
    Reset {
        target: Target,
        all_clear: bool,
        full: bool,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TextDecorator {
    /// Foreground BGR color (`0xFFFFFFFF` = inherit default).
    pub color: Option<u32>,
    /// Shadow/edge BGR color (`0xFFFFFFFF` = inherit default).
    pub shadow_color: Option<u32>,
    /// Font pixel height (`0` = inherit default).
    pub font_size: Option<i32>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    /// Outline/background BGR color (`0xFFFFFFFF` = inherit default).
    pub outline_color: Option<u32>,
    pub font_family: Option<String>,
    pub ruby: Option<String>,
}

impl TextDecorator {
    pub(super) fn is_default(&self) -> bool {
        self.color.is_none()
            && self.shadow_color.is_none()
            && self.font_size.is_none()
            && !self.bold
            && !self.italic
            && !self.underline
            && !self.strikeout
            && self.outline_color.is_none()
            && self.font_family.is_none()
            && self.ruby.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TextLink {
    pub event: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct InlineImage {
    pub source: String,
    pub align: u8,
    pub hover_source: Option<String>,
    pub down_source: Option<String>,
    pub margin_left: i32,
    pub margin_right: i32,
    pub margin_top: i32,
    pub margin_bottom: i32,
    pub speed: u32,
    pub link: Option<TextLink>,
}

#[derive(Debug)]
pub(super) enum Word {
    Text(String),
    StyledText {
        text: String,
        style: Option<Box<TextDecorator>>,
        speed: u32,
        link: Option<TextLink>,
    },
    Variable(String),
    StyledVariable {
        name: String,
        style: Option<Box<TextDecorator>>,
        link: Option<TextLink>,
    },
    /// Compiled LiveParser variable expression used by TpWord < 102 (glyph 0x07).
    VarExpr {
        expr: Expression,
        style: Option<Box<TextDecorator>>,
        link: Option<TextLink>,
    },
    Image(InlineImage),
    Line,
    Page,
    Pause,
    Clear,
    Conditional(Arc<str>, Box<Word>),
    Event(String),
    /// History-only text (TpWord glyph 0x0A); never shown in the main message box.
    History(String),
    /// History-only compiled LiveParser expression used by TpWord < 102 (glyph 0x0A).
    HistoryExpr(Expression),
    /// Row attributes (TpWord glyph 0x02).
    Div {
        align: u8,
        padleft: i32,
        padright: i32,
        noheight: i32,
    },
    Indent,
    Undent,
    Unsupported(&'static str),
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
    warnings: Vec<String>,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            offset: 0,
            warnings: Vec::new(),
        }
    }

    /// Record one deterministic diagnostic, deduplicated and bounded.
    fn warn(&mut self, message: impl Into<String>) {
        let message = message.into();
        if self.warnings.len() < MAX_WARNINGS && !self.warnings.iter().any(|item| *item == message)
        {
            self.warnings.push(message);
        }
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
        if let Some(value) =
            SHIFT_JIS.decode_without_bom_handling_and_without_replacement(bytes)
        {
            return Ok(value.into_owned());
        }
        GBK.decode_without_bom_handling_and_without_replacement(bytes)
            .map(|value| value.into_owned())
            .ok_or_else(|| self.error("invalid Windows-932/GBK string"))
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
            2 => Value::Float(decode_extended_float(self.take(10)?)),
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
                    let index = position * 8 + bit + 1;
                    if index > MAX_PROPERTY {
                        self.warn(format!(
                            "opcode {opcode:#04x} uses undefined property {index} (max {MAX_PROPERTY})"
                        ));
                    }
                    properties.insert(index, self.expression()?);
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

    fn flag_expr(value: bool) -> Expression {
        Expression(vec![Operation {
            opcode: 1,
            destination: String::new(),
            function: None,
            args: vec![Operand::Literal(Value::Flag(value))],
        }])
    }

    fn command(
        &mut self,
        version: u32,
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
                stop_event: if version > 0x6A {
                    self.expression()?
                } else {
                    Expression(Vec::new())
                },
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
                source: if version > 0x64 {
                    self.expression()?
                } else {
                    Expression(Vec::new())
                },
                stop_event: if version > 0x6A {
                    self.expression()?
                } else {
                    Expression(Vec::new())
                },
                difference_only: if version > 0x74 {
                    self.expression()?
                } else {
                    Expression(Vec::new())
                },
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
                let mut body = Reader::new(self.take(length)?);
                let text = body.words()?;
                self.warnings.append(&mut body.warnings);
                self.warnings.truncate(MAX_WARNINGS);
                Command::Text {
                    text,
                    target: self.expression()?,
                    history: self.expression()?,
                    wait: self.expression()?,
                    stop_event: if version > 0x6A {
                        self.expression()?
                    } else {
                        Self::flag_expr(true)
                    },
                }
            }
            21 => Command::MovieStop {
                target: self.expression()?,
                time: self.expression()?,
                wait: self.expression()?,
                stop_event: if version > 0x6A {
                    self.expression()?
                } else {
                    Expression(Vec::new())
                },
            },
            22 => Command::ClearHistory,
            23 => Command::Cinema(self.properties(opcode, table, rows, width)?),
            24 => Command::Caption(self.properties(opcode, table, rows, width)?),
            25 => Command::Menu(self.properties(opcode, table, rows, width)?),
            26 => Command::CloseMenu(self.expression()?),
            12 => Command::Movie(self.properties(opcode, table, rows, width)?),
            27 => {
                self.discard_string()?;
                Command::Comment
            }
            28 => Command::ClearText(self.expression()?),
            29 => Command::CallHist {
                target: self.expression()?,
                index: self.expression()?,
                count: self.expression()?,
                cut_break: self.expression()?,
                format_name: if version > 0x6E {
                    self.expression()?
                } else {
                    Expression(Vec::new())
                },
            },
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
            // GameSave(No, Page, Label, Caption): the slot/caption are expressions,
            // the resume page and label identify where a loaded save continues.
            38 => Command::GameSave {
                slot: self.expression()?,
                page: self.string()?,
                label: if version > 0x68 { self.u32()? } else { 0 },
                caption: self.expression()?,
            },
            39 => Command::GameLoad(self.expression()?),
            40 | 41 => Command::Reset {
                target: self.target()?,
                all_clear: self.byte()? != 0,
                full: opcode == 41,
            },
            42 => Command::Sound(self.properties(opcode, table, rows, width)?),
            43 => Command::Edit(self.properties(opcode, table, rows, width)?),
            44 => Command::Memo(self.properties(opcode, table, rows, width)?),
            45 => Command::Terminate,
            // DoEvent pumps the Windows message loop to avoid deadlocks; the
            // runtime has no message queue, so it is a safe no-op.
            46 => Command::Directive,
            47 => Command::ClrRead,
            48 => Command::MapImg(self.properties(opcode, table, rows, width)?),
            49 => Command::Wave(self.properties(opcode, table, rows, width)?),
            50 => Command::Tile(self.properties(opcode, table, rows, width)?),
            51 => Command::Slider(self.properties(opcode, table, rows, width)?),
            52 => Command::Scrollbar(self.properties(opcode, table, rows, width)?),
            53 => Command::Gauge(self.properties(opcode, table, rows, width)?),
            54 => Command::CgCaption(self.properties(opcode, table, rows, width)?),
            55 => Command::MediaPlay(self.expression()?),
            56 => Command::PreviewMenu(self.properties(opcode, table, rows, width)?),
            57 => Command::PropertyMotion {
                name: self.expression()?,
                target: self.expression()?,
                property: self.expression()?,
                value: self.expression()?,
                time: self.expression()?,
                move_type: self.expression()?,
                paused: if version > 0x6B {
                    self.expression()?
                } else {
                    Expression(Vec::new())
                },
            },
            58 => Command::FormatHistory(
                self.expression()?,
                if version > 0x6E {
                    self.expression()?
                } else {
                    Expression(Vec::new())
                },
            ),
            59 | 60 => Command::Cabinet(
                self.properties(opcode, table, rows, width)?,
                self.expression()?,
                self.expressions()?,
            ),
            36 => Command::Particle(self.properties(opcode, table, rows, width)?),
            37 => Command::Fire(self.properties(opcode, table, rows, width)?),
            // Compiler directives are removed from the scenario by LiveMaker itself.
            61..=63 => Command::Directive,
            // An unknown record has an unknown length: failing the parse keeps the
            // instruction stream consistent instead of guessing a payload size.
            _ => return Err(self.error(format!("unsupported LSB opcode {opcode:#04x}"))),
        })
    }

    fn words(&mut self) -> Result<Vec<Word>, ScriptError> {
        if self.take(6)? != b"TpWord" {
            return Err(self.error("invalid TpWord signature"));
        }
        let version = std::str::from_utf8(self.take(3)?)
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .ok_or_else(|| self.error("invalid TpWord version"))?;
        // Match pylivemaker's TpWord version layout across <100, 100, 101, 102..105+.
        let has_conditions = version >= 104;
        let new_links = version >= 105;
        let has_link_name = version < 105;
        let var_has_link_name = version > 100 && version < 105;
        let mut decorators = Vec::new();
        let decorator_min_size = if version < 100 { 27 } else { 38 };
        let decorator_count = self.count(decorator_min_size, MAX_WORDS)?;
        decorators.reserve(decorator_count);
        for _ in 0..decorator_count {
            let _count = self.u32()?;
            let raw_color = self.u32()?;
            let raw_shadow = self.u32()?;
            let raw_size = self.u32()? as i32;
            let style_bits = self.byte()?;
            let _edge_style = self.byte()?;
            let outline_color = if version < 100 {
                let raw = self.byte()?;
                (raw != 0xff).then_some(u32::from(raw))
            } else {
                let raw = self.u32()?;
                (raw <= 0xff_ffff).then_some(raw)
            };
            let font_family = self.string()?;
            let ruby = self.string()?;
            if version >= 100 {
                let _unk10 = self.u32()?;
                let _unk11 = self.u32()?;
            }
            let ruby = ruby.trim().to_owned();
            decorators.push(TextDecorator {
                color: (raw_color <= 0xff_ffff).then_some(raw_color),
                shadow_color: (raw_shadow <= 0xff_ffff).then_some(raw_shadow),
                font_size: (raw_size > 0).then_some(raw_size),
                bold: style_bits & 0x01 != 0,
                italic: style_bits & 0x02 != 0,
                underline: style_bits & 0x04 != 0,
                strikeout: style_bits & 0x08 != 0,
                outline_color,
                font_family: (!font_family.is_empty()).then_some(font_family),
                ruby: (!ruby.is_empty()).then_some(ruby),
            });
        }
        let mut conditions: Vec<Arc<str>> = Vec::new();
        if has_conditions {
            let condition_count = self.count(8, MAX_WORDS)?;
            conditions.reserve(condition_count);
            for _ in 0..condition_count {
                self.u32()?;
                conditions.push(Arc::<str>::from(self.string()?));
            }
        }
        let mut links: Vec<Option<TextLink>> = Vec::new();
        if new_links {
            let link_count = self.count(12, MAX_WORDS)?;
            links.reserve(link_count);
            for _ in 0..link_count {
                self.u32()?;
                let event = self.string()?;
                let label = self.string()?;
                links.push((!event.is_empty() || !label.is_empty()).then_some(TextLink {
                    event,
                    label,
                }));
            }
        }
        let count = self.count(1, MAX_WORDS)?;
        let mut words = Vec::new();
        let mut run = String::new();
        let mut run_style: Option<TextDecorator> = None;
        let mut run_speed: u32 = 0;
        let mut run_link: Option<TextLink> = None;
        let flush_run = |words: &mut Vec<Word>,
                         run: &mut String,
                         run_style: &mut Option<TextDecorator>,
                         run_speed: &mut u32,
                         run_link: &mut Option<TextLink>| {
            if run.is_empty() {
                return;
            }
            let text = std::mem::take(run);
            let style = run_style.take();
            let speed = std::mem::take(run_speed);
            let link = run_link.take();
            if style.is_none() && speed == 0 && link.is_none() {
                words.push(Word::Text(text));
            } else {
                words.push(Word::StyledText {
                    text,
                    style: style.map(Box::new),
                    speed,
                    link,
                });
            }
        };
        for _ in 0..count {
            let kind = self.byte()?;
            // LiveMaker silently ignores an unknown glyph: the type byte is the
            // whole record, so skipping it cannot desynchronize the stream.
            if !matches!(kind, 1..=7 | 9 | 10) {
                self.warn(format!(
                    "TpWord glyph kind {kind:#04x} ignored (at byte {:#x})",
                    self.offset - 1
                ));
                continue;
            }
            let condition = if has_conditions { self.u32()? as i32 } else { 0 };
            let cond_target = conditions
                .get(condition as usize)
                .filter(|target| !target.is_empty())
                .cloned();
            let word = match kind {
                1 => {
                    let link = if new_links {
                        links
                            .get(self.u32()? as usize)
                            .and_then(|entry| entry.clone())
                    } else if has_link_name {
                        let name = self.string()?;
                        (!name.is_empty()).then(|| TextLink {
                            event: name.clone(),
                            label: name,
                        })
                    } else {
                        None
                    };
                    let speed = self.u32()?;
                    let ch = u16::from_le_bytes(self.take(2)?.try_into().unwrap()).to_be_bytes();
                    let width = if ch[0] == 0 { 1 } else { 0 };
                    let piece = self.decode(&ch[width..])?;
                    let decorator_index = self.u32()? as usize;
                    let style = decorators
                        .get(decorator_index)
                        .filter(|dec| !dec.is_default())
                        .cloned();
                    if cond_target.is_none() {
                        if !run.is_empty()
                            && (run_style != style || run_speed != speed || run_link != link)
                        {
                            flush_run(
                                &mut words,
                                &mut run,
                                &mut run_style,
                                &mut run_speed,
                                &mut run_link,
                            );
                        }
                        if run.is_empty() {
                            run_style = style;
                            run_speed = speed;
                            run_link = link;
                        }
                        run.push_str(&piece);
                        continue;
                    }
                    if style.is_none() && speed == 0 && link.is_none() {
                        Word::Text(piece)
                    } else {
                        Word::StyledText {
                            text: piece,
                            style: style.map(Box::new),
                            speed,
                            link,
                        }
                    }
                }
                2 => {
                    let align = self.byte()?;
                    let (padleft, padright, noheight) = if version >= 105 {
                        (self.u32()? as i32, self.u32()? as i32, self.byte()? as i32)
                    } else {
                        (0, 0, 0)
                    };
                    Word::Div {
                        align,
                        padleft,
                        padright,
                        noheight,
                    }
                }
                3 => match self.byte()? {
                    0 => Word::Line,
                    1 => Word::Page,
                    2 => Word::Pause,
                    3 => Word::Clear,
                    _ => Word::Unsupported("TpWord unknown break type"),
                },
                4 => Word::Indent,
                5 => Word::Undent,
                6 => Word::Event(self.string()?),
                7 | 10 => {
                    let decorator_index = self.u32()? as usize;
                    if version > 100 {
                        self.u32()?; // unknown field (text speed)
                    }
                    let link = if new_links {
                        links
                            .get(self.u32()? as usize)
                            .and_then(|entry| entry.clone())
                    } else if var_has_link_name {
                        let name = self.string()?;
                        (!name.is_empty()).then(|| TextLink {
                            event: name.clone(),
                            label: name,
                        })
                    } else {
                        None
                    };
                    if version < 102 {
                        let expr = self.expression()?;
                        if kind == 10 {
                            Word::HistoryExpr(expr)
                        } else {
                            let style = decorators
                                .get(decorator_index)
                                .filter(|dec| !dec.is_default())
                                .cloned();
                            Word::VarExpr {
                                expr,
                                style: style.map(Box::new),
                                link,
                            }
                        }
                    } else {
                        let variable = self.string()?;
                        if kind == 10 {
                            Word::History(variable)
                        } else {
                            let style = decorators
                                .get(decorator_index)
                                .filter(|dec| !dec.is_default())
                                .cloned();
                            if style.is_none() && link.is_none() {
                                Word::Variable(variable)
                            } else {
                                Word::StyledVariable {
                                    name: variable,
                                    style: style.map(Box::new),
                                    link,
                                }
                            }
                        }
                    }
                }
                9 => {
                    let link = if new_links {
                        links
                            .get(self.u32()? as usize)
                            .and_then(|entry| entry.clone())
                    } else if has_link_name {
                        let name = self.string()?;
                        (!name.is_empty()).then(|| TextLink {
                            event: name.clone(),
                            label: name,
                        })
                    } else {
                        None
                    };
                    let speed = self.u32()?;
                    let source = self.string()?;
                    let align = self.byte()?;
                    let hover_source = if version >= 103 {
                        let s = self.string()?;
                        (!s.is_empty()).then_some(s)
                    } else {
                        None
                    };
                    let (margin_left, margin_right, margin_top, margin_bottom, down_source) =
                        if version >= 105 {
                            let ml = self.u32()? as i32;
                            let mr = self.u32()? as i32;
                            let mt = self.u32()? as i32;
                            let mb = self.u32()? as i32;
                            let ds = self.string()?;
                            (ml, mr, mt, mb, (!ds.is_empty()).then_some(ds))
                        } else {
                            (0, 0, 0, 0, None)
                        };
                    Word::Image(InlineImage {
                        source,
                        align,
                        hover_source,
                        down_source,
                        margin_left,
                        margin_right,
                        margin_top,
                        margin_bottom,
                        speed,
                        link,
                    })
                }
                // The guard above rejects anything else.
                _ => unreachable!(),
            };
            flush_run(
                &mut words,
                &mut run,
                &mut run_style,
                &mut run_speed,
                &mut run_link,
            );
            if let Some(target) = cond_target {
                words.push(Word::Conditional(target, Box::new(word)));
            } else {
                words.push(word);
            }
        }
        flush_run(
            &mut words,
            &mut run,
            &mut run_style,
            &mut run_speed,
            &mut run_link,
        );
        self.end()?;
        Ok(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_string(out: &mut Vec<u8>, value: &str) {
        out.extend((value.len() as u32).to_le_bytes());
        out.extend(value.as_bytes());
    }

    fn push_expr_literal(out: &mut Vec<u8>, value: i32) {
        out.extend(1u32.to_le_bytes()); // one operation
        out.push(1); // assignment operator
        push_string(out, ""); // destination
        out.extend(1u32.to_le_bytes()); // arity
        out.push(1); // integer literal operand
        out.extend(value.to_le_bytes());
    }

    fn push_empty_expr(out: &mut Vec<u8>) {
        out.extend(0u32.to_le_bytes());
    }

    fn push_target(out: &mut Vec<u8>, path: &str, line: u32) {
        push_string(out, path);
        out.extend(line.to_le_bytes());
    }

    fn push_instruction(out: &mut Vec<u8>, opcode: u8, line: u32, payload: &[u8]) {
        out.push(opcode);
        out.extend(0u32.to_le_bytes()); // indent
        out.push(0); // muted
        out.push(0); // not_update
        out.extend(line.to_le_bytes());
        out.extend(payload);
    }

    fn program(rows: u32, width: u32, table: Vec<u8>, body: &[u8], count: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(117u32.to_le_bytes());
        out.push(0); // flags
        out.extend(rows.to_le_bytes());
        out.extend(width.to_le_bytes());
        out.extend(table);
        out.extend(count.to_le_bytes());
        out.extend(body);
        out
    }

    fn char_payload(text: &str, version_105: bool) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(0i32.to_le_bytes()); // condition
        if version_105 {
            out.extend(0i32.to_le_bytes()); // link index
        } else {
            push_string(&mut out, "");
        }
        out.extend(0u32.to_le_bytes()); // text speed
        let mut encoded = [0u8; 2];
        for (index, byte) in text.bytes().enumerate().take(2) {
            encoded[index] = byte;
        }
        out.extend(u16::from_le_bytes(encoded).to_le_bytes());
        out.extend(0i32.to_le_bytes()); // decorator
        out
    }

    fn words_blob(version: &str, body: &[u8], count: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(b"TpWord");
        out.extend(version.as_bytes());
        out.extend(0u32.to_le_bytes()); // decorators
        out.extend(0u32.to_le_bytes()); // conditions
        out.extend(0u32.to_le_bytes()); // links
        out.extend(count.to_le_bytes());
        out.extend(body);
        out
    }

    #[test]
    fn every_formerly_fatal_opcode_keeps_its_record_boundary() {
        let mut body = Vec::new();
        let mut line = 0u32;
        let mut instruction = |payload: Vec<u8>, opcode: u8| {
            push_instruction(&mut body, opcode, line, &payload);
            line += 1;
        };
        // Movie (props only), CallHist (5 exprs), GameSave/GameLoad, PCReset/Reset.
        instruction(Vec::new(), 0x0c);
        let mut payload = Vec::new();
        for _ in 0..5 {
            push_empty_expr(&mut payload);
        }
        instruction(payload, 0x1d);
        let mut payload = Vec::new();
        push_expr_literal(&mut payload, 0);
        push_string(&mut payload, "save.lsb");
        payload.extend(46u32.to_le_bytes());
        push_empty_expr(&mut payload);
        instruction(payload, 0x26);
        let mut payload = Vec::new();
        push_expr_literal(&mut payload, 1);
        instruction(payload, 0x27);
        let mut payload = Vec::new();
        push_target(&mut payload, "start.lsb", 0);
        payload.push(1);
        instruction(payload, 0x28);
        let mut payload = Vec::new();
        push_target(&mut payload, "start.lsb", 0);
        payload.push(0);
        instruction(payload, 0x29);
        // DoEvent/ClrRead and the IFDEF family have no payload at all.
        instruction(Vec::new(), 0x2e);
        instruction(Vec::new(), 0x2f);
        instruction(Vec::new(), 0x3d);
        instruction(Vec::new(), 0x3e);
        instruction(Vec::new(), 0x3f);
        // Component commands whose properties are all disabled.
        for opcode in [0x24, 0x25, 0x2c, 0x30, 0x31, 0x32, 0x33, 0x35, 0x36] {
            instruction(Vec::new(), opcode);
        }
        let count = line;
        let bytes = program(64, 1, vec![0; 64], &body, count);
        let parsed = Program::parse(&bytes).unwrap();
        assert_eq!(parsed.command_count(), count as usize);
        let ignored = parsed
            .instructions
            .iter()
            .filter(|item| matches!(item.command, Command::Ignored(_)))
            .count();
        assert_eq!(ignored, 0, "Movie and the four effect/surface opcodes are now parsed");
        assert!(parsed
            .instructions
            .iter()
            .any(|item| matches!(&item.command, Command::Movie(_))));
        assert!(parsed
            .instructions
            .iter()
            .any(|item| matches!(&item.command, Command::Particle(_))));
        assert!(parsed
            .instructions
            .iter()
            .any(|item| matches!(&item.command, Command::Fire(_))));
        assert!(parsed
            .instructions
            .iter()
            .any(|item| matches!(&item.command, Command::MapImg(_))));
        assert!(parsed
            .instructions
            .iter()
            .any(|item| matches!(&item.command, Command::Wave(_))));
        assert!(parsed
            .instructions
            .iter()
            .any(|item| matches!(&item.command, Command::CallHist { .. })));
        assert!(parsed
            .instructions
            .iter()
            .any(|item| matches!(&item.command, Command::ClrRead)));
        assert!(parsed.instructions.iter().any(|item| matches!(
            &item.command,
            Command::GameSave { page, label: 46, .. } if page == "save.lsb"
        )));
        assert!(parsed
            .instructions
            .iter()
            .any(|item| matches!(&item.command, Command::GameLoad(_))));
        assert!(parsed
            .instructions
            .iter()
            .any(|item| matches!(item.command, Command::Directive)));
        assert!(parsed
            .instructions
            .iter()
            .any(|item| matches!(item.command, Command::Reset { full: false, .. })));
        assert!(parsed
            .instructions
            .iter()
            .any(|item| matches!(item.command, Command::Reset { full: true, .. })));
        assert_eq!(
            parsed
                .instructions
                .iter()
                .filter(|item| matches!(item.command, Command::Directive))
                .count(),
            4,
            "DoEvent plus the three IFDEF-family directives"
        );
        assert!(parsed.warnings().next().is_none());
    }

    #[test]
    fn unknown_and_history_only_glyphs_degrade_without_desync() {
        let mut body = Vec::new();
        body.push(0x08); // unknown glyph: one byte, no condition field
        body.push(0x01); // Char
        body.extend(char_payload("A", true));
        body.push(0x0a); // HistChar (TWdOpeVar layout)
        body.extend(0i32.to_le_bytes()); // condition
        body.extend(0i32.to_le_bytes()); // decorator
        body.extend(0u32.to_le_bytes()); // unknown
        body.extend(0i32.to_le_bytes()); // link
        push_string(&mut body, "Name");
        body.push(0x02); // Div
        body.extend(0i32.to_le_bytes()); // condition
        body.push(1); // align
        body.extend(4i32.to_le_bytes());
        body.extend(5i32.to_le_bytes());
        body.push(0); // noheight
        body.push(0x04); // Indent
        body.extend(0i32.to_le_bytes()); // condition
        body.push(0x05); // Undent
        body.extend(0i32.to_le_bytes()); // condition
        body.push(0x03); // Break
        body.extend(0i32.to_le_bytes()); // condition
        body.push(0); // line break
                      // Seven glyph records; the unknown one is skipped without a condition field.
        let blob = words_blob("105", &body, 7);
        let mut reader = Reader::new(&blob);
        let words = reader.words().unwrap();
        assert_eq!(words.len(), 6, "{words:?}");
        assert!(matches!(&words[0], Word::Text(text) if text == "A"));
        assert!(matches!(&words[1], Word::History(name) if name == "Name"));
        assert!(matches!(
            &words[2],
            Word::Div {
                align: 1,
                padleft: 4,
                padright: 5,
                noheight: 0
            }
        ));
        assert!(matches!(words[3], Word::Indent));
        assert!(matches!(words[4], Word::Undent));
        assert!(matches!(words[5], Word::Line));
        assert!(reader
            .warnings
            .iter()
            .any(|item| item.contains("glyph kind 0x08")));
        assert!(!reader.warnings.iter().any(|item| item.contains("break")));
    }

    #[test]
    fn version_104_history_glyphs_use_link_names() {
        let mut body = Vec::new();
        body.push(0x0a); // HistChar
        body.extend(0i32.to_le_bytes()); // condition
        body.extend(0i32.to_le_bytes()); // decorator
        body.extend(0u32.to_le_bytes()); // unknown
        push_string(&mut body, ""); // link name
        push_string(&mut body, "Seen");
        let mut blob = Vec::new();
        blob.extend(b"TpWord104");
        blob.extend(0u32.to_le_bytes()); // decorators
        blob.extend(0u32.to_le_bytes()); // conditions
        blob.extend(1u32.to_le_bytes()); // glyphs (no links section before v105)
        blob.extend(&body);
        let mut reader = Reader::new(&blob);
        let words = reader.words().unwrap();
        assert!(matches!(&words[0], Word::History(name) if name == "Seen"));
        assert!(reader.warnings.is_empty());
    }

    #[test]
    fn undefined_property_ids_warn_but_still_parse() {
        // Row 8 (Box) enables property 175 (21*8+6+1), above PR_PADDING_RIGHT.
        let mut table = vec![0u8; 64 * 22];
        table[8 * 22 + 21] = 1 << 6;
        let mut body = Vec::new();
        let mut payload = Vec::new();
        push_expr_literal(&mut payload, 0);
        push_instruction(&mut body, 8, 0, &payload);
        let bytes = program(64, 22, table, &body, 1);
        let parsed = Program::parse(&bytes).unwrap();
        let warnings: Vec<_> = parsed.warnings().collect();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("property 175"), "{warnings:?}");
    }

    #[test]
    fn tpword_parses_decorators_links_inline_images_and_speed() {
        let mut blob = Vec::new();
        blob.extend(b"TpWord105");
        // 2 decorators: index 0 default, index 1 styled.
        blob.extend(2u32.to_le_bytes());
        // Decorator 0 (all defaults)
        blob.extend(0u32.to_le_bytes()); // count
        blob.extend(u32::MAX.to_le_bytes()); // color
        blob.extend(u32::MAX.to_le_bytes()); // shadow color
        blob.extend(0u32.to_le_bytes()); // font size
        blob.push(0); // style bits
        blob.push(0); // edge style
        blob.extend(u32::MAX.to_le_bytes()); // outline color
        push_string(&mut blob, ""); // font family
        push_string(&mut blob, ""); // ruby
        blob.extend(u32::MAX.to_le_bytes());
        blob.extend(u32::MAX.to_le_bytes());
        // Decorator 1 (BGR red 0x0000FF, shadow green 0x00FF00, size 32, bold+italic+underline+strikeout, outline blue 0xFF0000)
        blob.extend(2u32.to_le_bytes());
        blob.extend(0x0000_00ffu32.to_le_bytes());
        blob.extend(0x0000_ff00u32.to_le_bytes());
        blob.extend(32u32.to_le_bytes());
        blob.push(0x0f);
        blob.push(1);
        blob.extend(0x00ff_0000u32.to_le_bytes());
        push_string(&mut blob, "Serif");
        push_string(&mut blob, "ruby");
        blob.extend(u32::MAX.to_le_bytes());
        blob.extend(u32::MAX.to_le_bytes());
        // Conditions: 0
        blob.extend(0u32.to_le_bytes());
        // Links: 2 (index 0 empty, index 1 active)
        blob.extend(2u32.to_le_bytes());
        blob.extend(0u32.to_le_bytes());
        push_string(&mut blob, "");
        push_string(&mut blob, "");
        blob.extend(1u32.to_le_bytes());
        push_string(&mut blob, "glossary\r\nterm1");
        push_string(&mut blob, "Term");
        // 4 glyphs: two styled linked chars ("Hi"), one styled var, one inline image
        blob.extend(4u32.to_le_bytes());
        for ch in [b'H', b'i'] {
            blob.push(0x01); // Char
            blob.extend(0i32.to_le_bytes()); // condition
            blob.extend(1u32.to_le_bytes()); // link index 1
            blob.extend(50u32.to_le_bytes()); // speed 50ms
            blob.extend(u16::from(ch).to_le_bytes());
            blob.extend(1u32.to_le_bytes()); // decorator 1
        }
        // Styled variable (kind 7)
        blob.push(0x07);
        blob.extend(0i32.to_le_bytes()); // condition
        blob.extend(1u32.to_le_bytes()); // decorator 1
        blob.extend(0u32.to_le_bytes()); // unk3
        blob.extend(1u32.to_le_bytes()); // link 1
        push_string(&mut blob, "Hero");
        // Inline image (kind 9)
        blob.push(0x09);
        blob.extend(0i32.to_le_bytes()); // condition
        blob.extend(1u32.to_le_bytes()); // link 1
        blob.extend(25u32.to_le_bytes()); // speed
        push_string(&mut blob, "ui\\icon.gal");
        blob.push(3); // center align
        push_string(&mut blob, "ui\\icon_hover.gal");
        blob.extend(2i32.to_le_bytes()); // margin left
        blob.extend(4i32.to_le_bytes()); // margin right
        blob.extend(1i32.to_le_bytes()); // margin top
        blob.extend(3i32.to_le_bytes()); // margin bottom
        push_string(&mut blob, "ui\\icon_down.gal");

        let mut reader = Reader::new(&blob);
        let words = reader.words().unwrap();
        assert!(reader.warnings.is_empty(), "{:?}", reader.warnings);
        assert_eq!(words.len(), 3, "{words:?}");
        match &words[0] {
            Word::StyledText {
                text,
                style,
                speed,
                link,
            } => {
                assert_eq!(text, "Hi");
                assert_eq!(*speed, 50);
                let dec = style.as_deref().expect("decorator preserved");
                assert_eq!(dec.color, Some(0x0000_00ff));
                assert_eq!(dec.shadow_color, Some(0x0000_ff00));
                assert_eq!(dec.outline_color, Some(0x00ff_0000));
                assert_eq!(dec.font_size, Some(32));
                assert!(dec.bold && dec.italic && dec.underline && dec.strikeout);
                assert_eq!(dec.font_family.as_deref(), Some("Serif"));
                assert_eq!(dec.ruby.as_deref(), Some("ruby"));
                let link = link.as_ref().expect("link preserved");
                assert_eq!(link.event, "glossary\r\nterm1");
                assert_eq!(link.label, "Term");
            }
            other => panic!("expected StyledText, got {other:?}"),
        }
        assert!(matches!(
            &words[1],
            Word::StyledVariable { name, style: Some(_), link: Some(_) } if name == "Hero"
        ));
        match &words[2] {
            Word::Image(img) => {
                assert_eq!(img.source, "ui\\icon.gal");
                assert_eq!(img.hover_source.as_deref(), Some("ui\\icon_hover.gal"));
                assert_eq!(img.down_source.as_deref(), Some("ui\\icon_down.gal"));
                assert_eq!(
                    (img.margin_left, img.margin_right, img.margin_top, img.margin_bottom),
                    (2, 4, 1, 3)
                );
                assert_eq!(img.speed, 25);
                assert!(img.link.is_some());
            }
            other => panic!("expected InlineImage, got {other:?}"),
        }
    }
}
