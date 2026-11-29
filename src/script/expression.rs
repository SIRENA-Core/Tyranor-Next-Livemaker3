use std::{cmp::Ordering, collections::HashMap, sync::Arc};

use super::{fail, ScriptError};

const MAX_ARRAY_ITEMS: usize = 4096;
const MAX_VALUE_BYTES: usize = 1_048_576;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Value {
    #[default]
    Empty,
    Int(i32),
    Float(f64),
    Flag(bool),
    Str(String),
    Array(Arc<Vec<Value>>),
}

impl Value {
    fn scalar(&self) -> &Self {
        match self {
            Self::Array(items) => items.first().map_or(&Self::Empty, Self::scalar),
            value => value,
        }
    }

    pub fn integer(&self) -> Result<i32, ScriptError> {
        match self {
            Self::Empty => Ok(0),
            Self::Int(value) => Ok(*value),
            Self::Flag(value) => Ok(i32::from(*value)),
            Self::Float(value)
                if value.is_finite() && *value >= i32::MIN as f64 && *value <= i32::MAX as f64 =>
            {
                Ok(value.trunc() as i32)
            }
            Self::Str(value) => {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    return Ok(0);
                }
                let parsed = match trimmed.strip_prefix('$') {
                    Some(hex) => u32::from_str_radix(hex, 16).map(|number| number as i32),
                    None => trimmed.parse(),
                };
                parsed.map_err(|_| fail(format!("expected integer, got {value:?}")))
            }
            _ => Err(fail("expected a signed 32-bit integer")),
        }
    }

    pub fn number(&self) -> Result<f64, ScriptError> {
        match self {
            Self::Float(value) => Ok(*value),
            Self::Str(value) => value.trim().parse().or_else(|_| {
                if value.trim().is_empty() {
                    Ok(0.0)
                } else {
                    Err(fail(format!("expected number, got {value:?}")))
                }
            }),
            _ => self.integer().map(f64::from),
        }
    }

    pub fn string(&self) -> Result<String, ScriptError> {
        match self {
            Self::Empty => Ok(String::new()),
            Self::Str(value) => Ok(value.clone()),
            Self::Int(value) => Ok(value.to_string()),
            Self::Float(value) => Ok(value.to_string()),
            Self::Flag(value) => Ok(i32::from(*value).to_string()),
            Self::Array(_) => Err(fail("array used as a string")),
        }
    }

    pub fn truth(&self) -> Result<bool, ScriptError> {
        self.number().map(|value| value != 0.0)
    }

    pub fn convert(self, kind: u8) -> Result<Self, ScriptError> {
        if matches!(self, Self::Array(_)) && kind <= 4 {
            return Ok(self);
        }
        match kind {
            0 => Ok(self),
            1 => self.integer().map(Self::Int),
            2 => self.number().map(Self::Float),
            3 => self.truth().map(Self::Flag),
            4 => self.string().map(Self::Str),
            _ => Err(fail(format!("invalid variable type {kind}"))),
        }
    }
}

#[derive(Debug)]
pub(super) enum Operand {
    Literal(Value),
    Variable(String),
}

#[derive(Debug)]
pub(super) struct Operation {
    pub opcode: u8,
    pub destination: String,
    pub function: Option<u8>,
    pub args: Vec<Operand>,
}

#[derive(Debug)]
pub(super) struct Expression(pub Vec<Operation>);

#[derive(Debug)]
struct Variable {
    kind: u8,
    value: Value,
}

#[derive(Debug, Default)]
pub(super) struct Variables {
    globals: HashMap<String, Variable>,
    frames: Vec<HashMap<String, Variable>>,
}

pub(super) type EngineFunction<'a> = dyn FnMut(u8, &[Value]) -> Result<Value, ScriptError> + 'a;

impl Variables {
    pub fn get(&self, name: &str) -> Result<&Value, ScriptError> {
        self.frames
            .last()
            .and_then(|frame| frame.get(name))
            .or_else(|| self.globals.get(name))
            .map(|variable| &variable.value)
            .ok_or_else(|| fail(format!("undefined variable {name:?}")))
    }

    pub fn declare_scoped(
        &mut self,
        name: String,
        kind: u8,
        value: Value,
        scope: u8,
    ) -> Result<(), ScriptError> {
        let value = value.convert(kind)?;
        let store = match (scope, self.frames.last_mut()) {
            (1 | 2, Some(frame)) => frame,
            _ => &mut self.globals,
        };
        store.insert(name, Variable { kind, value });
        Ok(())
    }

    /// Drop every global and call-frame variable (Reset).
    pub fn clear(&mut self) {
        self.globals.clear();
        self.frames.clear();
    }

    /// Drop only call-frame scopes, keeping globals (PCReset with AllClear).
    pub fn clear_frames(&mut self) {
        self.frames.clear();
    }

    pub fn enter_frame(&mut self) {
        self.frames.push(HashMap::new());
    }

    pub fn leave_frame(&mut self) {
        self.frames.pop();
    }

    pub fn assign(&mut self, name: String, value: Value) -> Result<(), ScriptError> {
        if let Some((array, index)) = name
            .strip_suffix(']')
            .and_then(|value| value.rsplit_once('['))
        {
            let index = self.array_index(index)?;
            return self.assign_element(array, index, value);
        }
        let scope = if self
            .frames
            .last()
            .is_some_and(|frame| frame.contains_key(&name))
        {
            2
        } else {
            0
        };
        let kind = self
            .frames
            .last()
            .and_then(|frame| frame.get(&name))
            .or_else(|| self.globals.get(&name))
            .map_or(0, |variable| variable.kind);
        self.declare_scoped(name, kind, value, scope)
    }

    pub fn remove(&mut self, name: &str) {
        self.take(name);
    }

    pub fn take(&mut self, name: &str) -> Value {
        self.frames
            .last_mut()
            .and_then(|frame| frame.remove(name))
            .or_else(|| self.globals.remove(name))
            .map_or(Value::Empty, |variable| variable.value)
    }

    pub fn evaluate(
        &mut self,
        expression: &Expression,
        engine: &mut EngineFunction<'_>,
    ) -> Result<Value, ScriptError> {
        let mut temporaries = HashMap::new();
        let mut array_elements = HashMap::new();
        let mut result = Value::Empty;
        for operation in &expression.0 {
            result = self.operation(operation, &temporaries, engine)?;
            if operation.destination.starts_with("____") {
                // DimTo temporaries carry an element reference as well as its current value.
                match (operation.opcode, operation.args.as_slice()) {
                    (0x0a, [Operand::Variable(array), index]) if !array.starts_with("____") => {
                        let index = match index {
                            Operand::Literal(value) => value.integer()?,
                            Operand::Variable(name) => match temporaries.get(name) {
                                Some(value) => value.integer()?,
                                None => self.read(name)?.integer()?,
                            },
                        };
                        array_elements
                            .insert(operation.destination.as_str(), (array.as_str(), index));
                    }
                    (1, _) => {
                        if let Some(&(array, index)) =
                            array_elements.get(operation.destination.as_str())
                        {
                            self.assign_element(array, index, result.clone())?;
                        }
                    }
                    _ => {
                        array_elements.remove(operation.destination.as_str());
                    }
                }
                temporaries.insert(operation.destination.clone(), result.clone());
            } else if !operation.destination.is_empty() {
                self.assign(operation.destination.clone(), result.clone())?;
            }
        }
        Ok(result)
    }

    fn operation(
        &mut self,
        operation: &Operation,
        temp: &HashMap<String, Value>,
        engine: &mut EngineFunction<'_>,
    ) -> Result<Value, ScriptError> {
        let read = |param: &Operand| -> Result<Value, ScriptError> {
            match param {
                Operand::Literal(value) => Ok(value.clone()),
                Operand::Variable(name) => match temp.get(name) {
                    Some(value) => Ok(value.clone()),
                    None => self.read(name),
                },
            }
        };
        if operation.opcode == 1 {
            return operation
                .args
                .last()
                .ok_or_else(|| fail("assignment has no operand"))
                .and_then(read);
        }
        if operation.function == Some(0xa0) {
            let [index, Operand::Variable(name), Operand::Variable(status)] =
                operation.args.as_slice()
            else {
                return Err(fail(
                    "DBGetTable requires an index and two output variables",
                ));
            };
            let table = engine(0xa0, &[read(index)?])?;
            let Value::Array(fields) = table else {
                return Ok(Value::Flag(false));
            };
            let [table_name, table_status] = fields.as_slice() else {
                return Err(fail("invalid database table information"));
            };
            self.assign(name.clone(), table_name.clone())?;
            self.assign(status.clone(), table_status.clone())?;
            return Ok(Value::Flag(true));
        }
        if operation.function == Some(0x42) {
            let [Operand::Variable(name), value] = operation.args.as_slice() else {
                return Err(fail("AddArray requires a variable and value"));
            };
            let value = read(value)?;
            let previous = self.get(name).cloned().unwrap_or_default();
            let mut array = match previous {
                Value::Array(array) => array,
                Value::Empty => Arc::new(Vec::new()),
                scalar => Arc::new(vec![scalar]),
            };
            let extra = match &value {
                Value::Array(values) => values.len(),
                _ => 1,
            };
            if extra > MAX_ARRAY_ITEMS.saturating_sub(array.len()) {
                return Err(fail("array item limit exceeded"));
            }
            let items = Arc::make_mut(&mut array);
            match value {
                Value::Array(values) => items.extend(values.iter().cloned()),
                scalar => items.push(scalar),
            }
            let count = items.len() as i32;
            self.assign(name.clone(), Value::Array(array))?;
            return Ok(Value::Int(count));
        }
        let args = operation
            .args
            .iter()
            .map(read)
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(function) = operation.function {
            return self.function(function, &args, &operation.args, engine);
        }
        let [left, right] = args.as_slice() else {
            return Err(fail(format!(
                "invalid operand count for operator {:#04x}",
                operation.opcode
            )));
        };
        binary(
            operation.opcode,
            left,
            right,
            self.get(&operation.destination).ok(),
        )
    }

    pub fn read(&self, name: &str) -> Result<Value, ScriptError> {
        if let Ok(value) = self.get(name) {
            return Ok(value.clone());
        }
        if let Some((array, index)) = name
            .strip_suffix(']')
            .and_then(|value| value.rsplit_once('['))
        {
            return index_array(self.get(array)?, self.array_index(index)?);
        }
        Err(fail(format!("undefined variable {name:?}")))
    }

    fn array_index(&self, index: &str) -> Result<i32, ScriptError> {
        match index.parse() {
            Ok(index) => Ok(index),
            Err(_) => self.read(index)?.integer(),
        }
    }

    fn assign_element(&mut self, name: &str, index: i32, value: Value) -> Result<(), ScriptError> {
        let index = index as usize;
        if index >= MAX_ARRAY_ITEMS {
            return Err(fail("array assignment index out of range"));
        }
        let mut items = match self.get(name)?.clone() {
            Value::Array(items) => items,
            Value::Empty => Arc::new(Vec::new()),
            value => Arc::new(vec![value]),
        };
        let elements = Arc::make_mut(&mut items);
        if index >= elements.len() {
            elements.resize(index + 1, Value::Empty);
        }
        elements[index] = value;
        self.assign(name.to_owned(), Value::Array(items))
    }

    fn function(
        &mut self,
        opcode: u8,
        args: &[Value],
        operands: &[Operand],
        engine: &mut EngineFunction<'_>,
    ) -> Result<Value, ScriptError> {
        match (opcode, args) {
            (0x00, [value]) => Ok(Value::Str(value.integer()?.to_string())),
            (0x04, [Value::Array(values)]) => Ok(Value::Int(values.len() as i32)),
            (0x04, [value]) => Ok(Value::Int(i32::from(!value.string()?.is_empty()))),
            (0x05, [value]) => Ok(Value::Int(
                encoding_rs::SHIFT_JIS.encode(&value.string()?).0.len() as i32,
            )),
            (0x06, [value]) => Ok(Value::Int(value.string()?.chars().count() as i32)),
            (0x07 | 0x08, [value, index] | [value, index, _]) => {
                let index = index.integer()?.saturating_sub(1).max(0) as usize;
                let count = args
                    .get(2)
                    .map(Value::integer)
                    .transpose()?
                    .unwrap_or(i32::MAX)
                    .max(0) as usize;
                Ok(Value::Str(
                    value.string()?.chars().skip(index).take(count).collect(),
                ))
            }
            (0x0f | 0x10, [needle, text]) => {
                let needle = needle.string()?;
                let text = text.string()?;
                Ok(Value::Int(text.find(&needle).map_or(0, |index| {
                    (if opcode == 0x0f {
                        encoding_rs::SHIFT_JIS.encode(&text[..index]).0.len()
                    } else {
                        text[..index].chars().count()
                    }) as i32
                        + 1
                })))
            }
            (0x11 | 0x12, [value]) => Ok(Value::Str(value.string()?.trim().to_owned())),
            (0x14, [value]) => Ok(Value::Flag(!value.truth()?)),
            (0x15 | 0x16, [value, amount]) => {
                let [Operand::Variable(name), _] = operands else {
                    return Err(fail("array operation requires a variable"));
                };
                let (count, item) = if opcode == 0x15 {
                    (amount.integer()? as usize, Value::Empty)
                } else {
                    let Value::Array(items) = value else {
                        return Err(fail("FillMem requires an array"));
                    };
                    (items.len(), amount.clone())
                };
                if count > MAX_ARRAY_ITEMS {
                    return Err(fail("array item limit exceeded"));
                }
                self.assign(name.clone(), Value::Array(Arc::new(vec![item; count])))?;
                Ok(Value::Int(count as i32))
            }
            (0x1c, [Value::Array(values)] | [Value::Array(values), _]) => {
                let delimiter = args
                    .get(1)
                    .map(Value::string)
                    .transpose()?
                    .unwrap_or_else(|| "\r\n".to_owned());
                let mut joined = String::new();
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        append(&mut joined, &delimiter)?;
                    }
                    append(&mut joined, &value.string()?)?;
                }
                Ok(Value::Str(joined))
            }
            (0x1c, [source] | [source, _]) => Ok(Value::Str(source.string()?)),
            (0x1d, [source, _] | [source, _, _]) => {
                let Some(Operand::Variable(destination)) = operands.get(1) else {
                    return Err(fail("StringToArray requires a destination variable"));
                };
                let text = source.string()?;
                let delimiter = args.get(2).map(Value::string).transpose()?;
                let values = text_array(&text, delimiter.as_deref())?;
                self.assign(destination.clone(), values)?;
                Ok(Value::Int(0))
            }
            (0x1e, [source, needle, ..]) if args.len() <= 4 => {
                let sensitive = args.get(2).map(Value::truth).transpose()?.unwrap_or(true);
                let partial = args.get(3).map(Value::truth).transpose()?.unwrap_or(false);
                let normalize = |text: String| if sensitive { text } else { text.to_lowercase() };
                let needle = normalize(needle.string()?);
                let items = match source {
                    Value::Array(items) => items.as_slice(),
                    _ => std::slice::from_ref(source),
                };
                for (i, item) in items.iter().enumerate() {
                    let item = normalize(item.string()?);
                    if (partial && item.contains(&needle)) || item == needle {
                        return Ok(Value::Int(i as i32));
                    }
                }
                Ok(Value::Int(-1))
            }
            (0x20, [_, filters @ ..]) if args.len() <= 4 => {
                let Some(Operand::Variable(destination)) = operands.first() else {
                    return Err(fail("ListCompo requires a destination variable"));
                };
                let objects = engine(opcode, filters)?;
                let Value::Array(items) = &objects else {
                    return Err(fail("expected component names"));
                };
                let count = items.len();
                let names = if count == 0 { Value::Empty } else { objects };
                self.assign(destination.clone(), names)?;
                Ok(Value::Int(count as i32))
            }
            (0x25, [value]) => Ok(Value::Int(value.integer()?)),
            (0x26, [value]) => Ok(Value::Float(value.number()?)),
            (0x32, [name]) => Ok(Value::Flag(self.get(&name.string()?).is_ok())),
            (0x48, [_, path]) => {
                let [Operand::Variable(destination), _] = operands else {
                    return Err(fail("LoadTextFile requires a destination variable"));
                };
                let source = engine(0x48, std::slice::from_ref(path))?;
                self.assign(destination.clone(), text_array(&source.string()?, None)?)?;
                Ok(Value::Flag(true))
            }
            (0x49, [value]) => Ok(Value::Str(value.string()?.to_lowercase())),
            (0x4a, [value]) => Ok(Value::Str(value.string()?.to_uppercase())),
            (0x4d, [value]) => {
                let path = value.string()?;
                let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
                Ok(Value::Str(
                    name.rfind('.')
                        .map_or("", |index| &name[index..])
                        .to_owned(),
                ))
            }
            (0x51, [delimiters, value, index]) => {
                let delimiters = delimiters.string()?;
                let character = value
                    .string()?
                    .chars()
                    .nth(index.integer()?.saturating_sub(1) as usize);
                Ok(Value::Flag(
                    character.is_some_and(|ch| delimiters.contains(ch)),
                ))
            }
            (0x7e | 0x7f, [left, right]) => {
                let (left, right) = (left.integer()?, right.integer()?);
                Ok(Value::Int(if opcode == 0x7e {
                    left.min(right)
                } else {
                    left.max(right)
                }))
            }
            (0x85, [delimiter, value]) => {
                let delimiter = delimiter.string()?;
                let mut text = value.string()?;
                if !text.is_empty() {
                    append(&mut text, &delimiter)?;
                }
                Ok(Value::Str(text))
            }
            (0x88, [source]) => {
                let source = source.string()?;
                let mut parser = DynamicExpression(&source);
                let destination = parser.reference()?;
                if !parser.consume("=") {
                    return Err(fail("Calc requires an assignment"));
                }
                let value = parser.value(self, engine, 0)?;
                if !parser.0.trim().is_empty() {
                    return Err(fail("unexpected input after Calc assignment"));
                }
                self.assign(destination.to_owned(), value.clone())?;
                Ok(value)
            }
            (0xa5, [Value::Array(values), ..]) if args.len() <= 2 => {
                let Some(Operand::Variable(name)) = operands.first() else {
                    return Err(fail("TrimArray requires an array variable"));
                };
                let filtered = values
                    .iter()
                    .filter(|value| match args.get(1) {
                        Some(needle) => *value != needle,
                        None => {
                            !matches!(value, Value::Empty | Value::Int(0) | Value::Flag(false))
                                && !matches!(value, Value::Float(number) if *number == 0.0)
                                && !matches!(value, Value::Str(text) if text.is_empty())
                        }
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                let count = filtered.len() as i32;
                self.assign(name.clone(), Value::Array(Arc::new(filtered)))?;
                Ok(Value::Int(count))
            }
            _ => engine(opcode, args),
        }
    }
}

/// Runtime Calc assignments use source syntax instead of compiled operands.
/// Support references, literals, concatenation and component property reads.
struct DynamicExpression<'a>(&'a str);

impl<'a> DynamicExpression<'a> {
    fn consume(&mut self, token: &str) -> bool {
        if let Some(rest) = self.0.trim_start().strip_prefix(token) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn reference(&mut self) -> Result<&'a str, ScriptError> {
        self.0 = self.0.trim_start();
        let end = self
            .0
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '=' | '(' | ')' | ',' | '+' | '"'))
            .unwrap_or(self.0.len());
        let (name, rest) = self.0.split_at(end);
        self.0 = rest;
        if name.is_empty() {
            return Err(fail("expected an operand in Calc assignment"));
        }
        Ok(name)
    }

    fn value(
        &mut self,
        variables: &Variables,
        engine: &mut EngineFunction<'_>,
        depth: usize,
    ) -> Result<Value, ScriptError> {
        let first = self.atom(variables, engine, depth)?;
        if !self.consume("++") {
            return Ok(first);
        }
        let mut result = first.string()?;
        loop {
            append(&mut result, &self.atom(variables, engine, depth)?.string()?)?;
            if !self.consume("++") {
                return Ok(Value::Str(result));
            }
        }
    }

    fn atom(
        &mut self,
        variables: &Variables,
        engine: &mut EngineFunction<'_>,
        depth: usize,
    ) -> Result<Value, ScriptError> {
        if self.consume("\"") {
            let end = self
                .0
                .find('"')
                .ok_or_else(|| fail("unterminated Calc string"))?;
            let text = &self.0[..end];
            self.0 = &self.0[end + 1..];
            return Ok(Value::Str(text.to_owned()));
        }
        let name = self.reference()?;
        if name.eq_ignore_ascii_case("GetProp") && self.consume("(") {
            if depth >= 16 {
                return Err(fail("Calc nesting limit exceeded"));
            }
            let component = self.value(variables, engine, depth + 1)?;
            if !self.consume(",") {
                return Err(fail("Calc GetProp requires two arguments"));
            }
            let index = self.value(variables, engine, depth + 1)?;
            if !self.consume(")") {
                return Err(fail("unterminated Calc GetProp"));
            }
            return engine(0x02, &[component, index]);
        }
        match name.parse::<i32>() {
            Ok(integer) => Ok(Value::Int(integer)),
            Err(_) => variables.read(name),
        }
    }
}

fn binary(
    opcode: u8,
    left: &Value,
    right: &Value,
    destination: Option<&Value>,
) -> Result<Value, ScriptError> {
    if opcode == 0x0a {
        return index_array(left, right.integer()?);
    }
    let (left, right) = (left.scalar(), right.scalar());
    if opcode == 0x13 || (opcode == 2 && matches!(destination, Some(Value::Str(_)))) {
        let mut value = left.string()?;
        append(&mut value, &right.string()?)?;
        return Ok(Value::Str(value));
    }
    if matches!(opcode, 0x0c..=0x10 | 0x14) {
        let order = match (left, right) {
            (Value::Str(l), Value::Str(r)) => Some(l.cmp(r)),
            (Value::Empty, Value::Str(r)) => Some("".cmp(r)),
            (Value::Str(l), Value::Empty) => Some(l.as_str().cmp("")),
            _ => left.number()?.partial_cmp(&right.number()?),
        };
        let flag = match opcode {
            0x0c => order == Some(Ordering::Equal),
            0x0d => order == Some(Ordering::Greater),
            0x0e => order == Some(Ordering::Less),
            0x0f => matches!(order, Some(Ordering::Equal | Ordering::Greater)),
            0x10 => matches!(order, Some(Ordering::Equal | Ordering::Less)),
            0x14 => order != Some(Ordering::Equal),
            _ => unreachable!(),
        };
        return Ok(Value::Flag(flag));
    }
    if matches!(left, Value::Float(_))
        || matches!(right, Value::Float(_))
        || matches!(destination, Some(Value::Float(_)))
    {
        let left = left.number()?;
        let right = right.number()?;
        return match opcode {
            2 => Ok(Value::Float(left + right)),
            3 => Ok(Value::Float(left - right)),
            4 => Ok(Value::Float(left * right)),
            5 if right != 0.0 => Ok(Value::Float(left / right)),
            6 if right != 0.0 => Ok(Value::Float(left % right)),
            5 | 6 => Err(fail("division by zero")),
            _ => Err(fail(format!(
                "unsupported floating-point operator {opcode:#04x}"
            ))),
        };
    }
    let left = left.integer()?;
    let right = right.integer()?;
    let value = match opcode {
        2 => left.wrapping_add(right),
        3 => left.wrapping_sub(right),
        4 => left.wrapping_mul(right),
        5 if right != 0 => left.wrapping_div(right),
        6 if right != 0 => left.wrapping_rem(right),
        5 | 6 => return Err(fail("division by zero")),
        7 => left | right,
        8 => left & right,
        9 => left ^ right,
        0x11 => left.wrapping_shl(right as u32),
        0x12 => ((left as u32).wrapping_shr(right as u32)) as i32,
        _ => {
            return Err(fail(format!(
                "unsupported expression operator {opcode:#04x}"
            )))
        }
    };
    Ok(Value::Int(value))
}

fn index_array(array: &Value, index: i32) -> Result<Value, ScriptError> {
    match array {
        Value::Array(values) => Ok(values.get(index as usize).cloned().unwrap_or_default()),
        Value::Empty => Ok(Value::Empty),
        scalar if index == 0 => Ok(scalar.clone()),
        _ => Err(fail("array index applied to non-array value")),
    }
}

fn text_array(text: &str, delimiter: Option<&str>) -> Result<Value, ScriptError> {
    let values: Vec<_> = match delimiter.filter(|delimiter| !delimiter.is_empty()) {
        Some(delimiter) => text
            .split(delimiter)
            .take(MAX_ARRAY_ITEMS + 1)
            .map(|part| Value::Str(part.to_owned()))
            .collect(),
        None => text
            .lines()
            .take(MAX_ARRAY_ITEMS + 1)
            .map(|part| Value::Str(part.to_owned()))
            .collect(),
    };
    if values.len() > MAX_ARRAY_ITEMS {
        return Err(fail("array item limit exceeded"));
    }
    Ok(Value::Array(Arc::new(values)))
}

pub(super) fn append(text: &mut String, suffix: &str) -> Result<(), ScriptError> {
    if suffix.len() > MAX_VALUE_BYTES.saturating_sub(text.len()) {
        return Err(fail("text size limit exceeded"));
    }
    text.push_str(suffix);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Expression, Operand, Operation, Value, Variables};
    use std::sync::Arc;

    #[test]
    fn assignment_through_a_compiled_array_element_updates_the_original_variable() {
        let mut vars = Variables::default();
        let text = |value: &str| Value::Str(value.into());
        let var = |name: &str| Operand::Variable(name.into());
        vars.assign(
            "components".into(),
            Value::Array(Arc::new(vec![text("panel"), text("shade")])),
        )
        .unwrap();
        vars.assign("i".into(), Value::Int(1)).unwrap();
        let operation = |opcode, destination: &str, args| Operation {
            opcode,
            destination: destination.into(),
            function: None,
            args,
        };
        let expression = Expression(vec![
            operation(0x0a, "____d_1", vec![var("components"), var("i")]),
            operation(
                0x13,
                "____2",
                vec![var("____d_1"), Operand::Literal(text("_2"))],
            ),
            operation(1, "____d_1", vec![var("____2")]),
        ]);
        vars.evaluate(&expression, &mut |_, _| unreachable!())
            .unwrap();
        assert_eq!(vars.read("components[0]").unwrap(), text("panel"));
        assert_eq!(vars.read("components[1]").unwrap(), text("shade_2"));
        vars.assign("components[i]".into(), text("shade")).unwrap();
        assert_eq!(vars.read("components[1]").unwrap(), text("shade"));
    }

    #[test]
    fn add_delimiter_appends_only_to_nonempty_strings() {
        for (delimiter, text, expected) in [
            ("+", "文字列", "文字列+"),
            ("+", "", ""),
            ("+", "文字列+", "文字列++"),
            ("\r\n", "", ""),
            ("\r\n", "12", "12\r\n"),
        ] {
            let expression = Expression(vec![Operation {
                opcode: 0x0b,
                destination: String::new(),
                function: Some(0x85),
                args: vec![
                    Operand::Literal(Value::Str(delimiter.into())),
                    Operand::Literal(Value::Str(text.into())),
                ],
            }]);
            let result = Variables::default()
                .evaluate(&expression, &mut |_, _| {
                    panic!("expected a built-in function")
                })
                .unwrap();
            assert_eq!(result, Value::Str(expected.into()));
        }
    }
}
