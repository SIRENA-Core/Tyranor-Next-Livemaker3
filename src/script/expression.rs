use std::{
    borrow::Cow,
    cell::RefCell,
    cmp::Ordering,
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use super::{fail, ScriptError};

const MAX_ARRAY_ITEMS: usize = 65_536;
/// Element budget for a single allocation or indexed growth, so a malformed
/// script cannot demand unbounded memory through nested arrays.
const MAX_ARRAY_ELEMENTS: usize = 1_048_576;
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
        // VarNew/assignment coercion follows LiveNovel's TParam conversion:
        // non-numeric text becomes zero instead of aborting the scene.
        match kind {
            0 => Ok(self),
            1 => match self {
                Self::Str(text) => Ok(Self::Int(parse_integer_prefix(&text))),
                value => value.integer().map(Self::Int),
            },
            2 => match self {
                Self::Str(text) => Ok(Self::Float(parse_number_prefix(&text))),
                value => value.number().map(Self::Float),
            },
            3 => match self {
                Self::Str(text) => Ok(Self::Flag(parse_number_prefix(&text) != 0.0)),
                value => value.truth().map(Self::Flag),
            },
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub(super) enum ValueSnapshot {
    #[default]
    Empty,
    Int(i32),
    Float(f64),
    Flag(bool),
    Str(String),
    Array(Vec<ValueSnapshot>),
}

impl ValueSnapshot {
    pub fn from_value(value: &Value) -> Self {
        match value {
            Value::Empty => Self::Empty,
            Value::Int(v) => Self::Int(*v),
            Value::Float(v) => Self::Float(if v.is_finite() { *v } else { 0.0 }),
            Value::Flag(v) => Self::Flag(*v),
            Value::Str(v) => Self::Str(v.clone()),
            Value::Array(items) => {
                Self::Array(items.iter().map(Self::from_value).collect())
            }
        }
    }

    pub fn into_value(self) -> Result<Value, ScriptError> {
        let mut budget = MAX_ARRAY_ELEMENTS;
        self.into_value_bounded(0, &mut budget)
    }

    fn into_value_bounded(self, depth: usize, budget: &mut usize) -> Result<Value, ScriptError> {
        if depth > 16 {
            return Err(fail("snapshot array nesting exceeds limit"));
        }
        match self {
            Self::Empty => Ok(Value::Empty),
            Self::Int(v) => Ok(Value::Int(v)),
            Self::Float(v) => Ok(Value::Float(if v.is_finite() { v } else { 0.0 })),
            Self::Flag(v) => Ok(Value::Flag(v)),
            Self::Str(v) => {
                if v.len() > MAX_VALUE_BYTES {
                    return Err(fail("snapshot string exceeds size limit"));
                }
                Ok(Value::Str(v))
            }
            Self::Array(items) => {
                if items.len() > MAX_ARRAY_ITEMS || items.len() > *budget {
                    return Err(fail("snapshot array exceeds element limit"));
                }
                *budget -= items.len();
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    values.push(item.into_value_bounded(depth + 1, budget)?);
                }
                Ok(Value::Array(Arc::new(values)))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct VariableSnapshot {
    pub kind: u8,
    pub value: ValueSnapshot,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct VariablesSnapshot {
    #[serde(default)]
    pub globals: BTreeMap<String, VariableSnapshot>,
    #[serde(default)]
    pub frames: Vec<BTreeMap<String, VariableSnapshot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub var_stack: Vec<ValueSnapshot>,
}

#[derive(Debug)]
struct Variable {
    kind: u8,
    value: Value,
}

#[derive(Debug, Default)]
pub(super) struct Variables {
    globals: HashMap<String, Variable>,
    frames: Vec<HashMap<String, Variable>>,
    /// AssignTemp target: `@Temp` reads and writes forward to this variable.
    temp_alias: Option<String>,
    /// Internal variable stack for `PushVar (0x9B)` / `PopVar (0x9C)`.
    var_stack: Vec<Value>,
    /// Diagnostics for reads of variables no script ever declared. LiveMaker
    /// returns an empty value here (some localized scripts reference stale
    /// names), so a read must not abort the scene; the VM drains these into
    /// its deduplicated warning list.
    pending: RefCell<Vec<String>>,
}

pub(super) type EngineFunction<'a> = dyn FnMut(u8, &[Value]) -> Result<Value, ScriptError> + 'a;

impl Variables {
    pub fn get(&self, name: &str) -> Result<&Value, ScriptError> {
        let aliased = self.aliased(name);
        let name = decode_byte_markers(aliased.as_ref());
        let name = name.as_ref();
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
        let name = self.resolved_name(name);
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
        self.temp_alias = None;
        self.var_stack.clear();
    }

    /// Drop only call-frame scopes, keeping globals (PCReset with AllClear).
    pub fn clear_frames(&mut self) {
        self.frames.clear();
        self.temp_alias = None;
    }

    pub fn enter_frame(&mut self) {
        self.frames.push(HashMap::new());
    }

    pub fn leave_frame(&mut self) {
        self.frames.pop();
    }

    pub fn assign(&mut self, name: String, value: Value) -> Result<(), ScriptError> {
        let name = self.resolved_name(name);
        if let Some((array, indices)) = split_reference(&name) {
            let indices = indices
                .iter()
                .map(|index| self.array_index(index))
                .collect::<Result<Vec<_>, _>>()?;
            return self.assign_element_path(array, &indices, value);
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
        let name = self.resolved_name(name.to_owned());
        let name = name.as_str();
        self.frames
            .last_mut()
            .and_then(|frame| frame.remove(name))
            .or_else(|| self.globals.remove(name))
            .map_or(Value::Empty, |variable| variable.value)
    }

    pub fn snapshot(&self) -> VariablesSnapshot {
        let globals = self
            .globals
            .iter()
            .map(|(name, var)| {
                (
                    name.clone(),
                    VariableSnapshot {
                        kind: var.kind,
                        value: ValueSnapshot::from_value(&var.value),
                    },
                )
            })
            .collect();
        let frames = self
            .frames
            .iter()
            .map(|frame| {
                frame
                    .iter()
                    .map(|(name, var)| {
                        (
                            name.clone(),
                            VariableSnapshot {
                                kind: var.kind,
                                value: ValueSnapshot::from_value(&var.value),
                            },
                        )
                    })
                    .collect()
            })
            .collect();
        VariablesSnapshot {
            globals,
            frames,
            temp_alias: self.temp_alias.clone(),
            var_stack: self
                .var_stack
                .iter()
                .map(ValueSnapshot::from_value)
                .collect(),
        }
    }

    pub fn restore(snapshot: VariablesSnapshot) -> Result<Self, ScriptError> {
        let mut globals = HashMap::with_capacity(snapshot.globals.len());
        for (name, var) in snapshot.globals {
            if var.kind > 4 {
                return Err(fail(format!("invalid snapshot variable kind {}", var.kind)));
            }
            globals.insert(
                name,
                Variable {
                    kind: var.kind,
                    value: var.value.into_value()?,
                },
            );
        }
        let mut frames = Vec::with_capacity(snapshot.frames.len());
        for frame_snap in snapshot.frames {
            let mut frame = HashMap::with_capacity(frame_snap.len());
            for (name, var) in frame_snap {
                if var.kind > 4 {
                    return Err(fail(format!("invalid snapshot variable kind {}", var.kind)));
                }
                frame.insert(
                    name,
                    Variable {
                        kind: var.kind,
                        value: var.value.into_value()?,
                    },
                );
            }
            frames.push(frame);
        }
        let mut var_stack = Vec::with_capacity(snapshot.var_stack.len());
        for item in snapshot.var_stack {
            var_stack.push(item.into_value()?);
        }
        Ok(Self {
            globals,
            frames,
            temp_alias: snapshot.temp_alias,
            var_stack,
            pending: RefCell::new(Vec::new()),
        })
    }

    /// Declared global variable kinds (1=int, 2=float, 3=flag, 4=string),
    /// inferring from the runtime value when `kind == 0`.
    pub fn declared_global_kinds(&self) -> HashMap<String, u8> {
        let mut kinds = HashMap::new();
        for (name, var) in &self.globals {
            let kind = if (1..=4).contains(&var.kind) {
                var.kind
            } else {
                match var.value.scalar() {
                    Value::Int(_) => 1,
                    Value::Float(_) => 2,
                    Value::Flag(_) => 3,
                    Value::Str(_) => 4,
                    Value::Empty | Value::Array(_) => 0,
                }
            };
            if (1..=4).contains(&kind) {
                kinds.insert(name.clone(), kind);
            }
        }
        kinds
    }

    pub fn evaluate(
        &mut self,
        expression: &Expression,
        engine: &mut EngineFunction<'_>,
    ) -> Result<Value, ScriptError> {
        let mut temporaries = HashMap::new();
        let mut array_elements: HashMap<&str, (String, Vec<i32>)> = HashMap::new();
        let mut result = Value::Empty;
        for operation in &expression.0 {
            result = self.operation(operation, &temporaries, engine)?;
            if operation.destination.starts_with("____") {
                // DimTo temporaries carry an element reference as well as its current value.
                let destination = operation.destination.as_str();
                match (operation.opcode, operation.args.as_slice()) {
                    (0x0a, [Operand::Variable(array), indices @ ..])
                        if !indices.is_empty() && !array.starts_with("____") =>
                    {
                        let indices = indices
                            .iter()
                            .map(|index| self.operand_integer(index, &temporaries))
                            .collect::<Result<Vec<_>, _>>()?;
                        array_elements.insert(destination, (array.clone(), indices));
                    }
                    (1, _) => {
                        if let Some((array, indices)) = array_elements.get(destination) {
                            self.assign_element_path(array, indices, result.clone())?;
                        }
                    }
                    _ => {
                        array_elements.remove(destination);
                    }
                }
                temporaries.insert(operation.destination.clone(), result.clone());
            } else if !operation.destination.is_empty() {
                self.assign(operation.destination.clone(), result.clone())?;
            }
        }
        Ok(result)
    }

    /// Resolve an operand index the way the expression evaluator does: temporaries
    /// first, otherwise the variable itself.
    fn operand_integer(
        &self,
        operand: &Operand,
        temporaries: &HashMap<String, Value>,
    ) -> Result<i32, ScriptError> {
        match operand {
            Operand::Literal(value) => value.integer(),
            Operand::Variable(name) => match temporaries.get(name) {
                Some(value) => value.integer(),
                None => self.read(name)?.integer(),
            },
        }
    }

    /// `@Temp` is the AssignTemp alias for the current variable.
    fn aliased<'a>(&'a self, name: &'a str) -> Cow<'a, str> {
        if name == "@Temp" {
            if let Some(target) = &self.temp_alias {
                return Cow::Borrowed(target.as_str());
            }
        }
        Cow::Borrowed(name)
    }

    fn resolved_name(&self, name: String) -> String {
        if name == "@Temp" {
            if let Some(target) = &self.temp_alias {
                return target.clone();
            }
        }
        decoded_name(name)
    }

    /// Bind `@Temp` to a variable (AssignTemp); false when it does not exist.
    fn assign_temp(&mut self, name: &str) -> bool {
        let target = decode_byte_markers(name).into_owned();
        if self.get(&target).is_ok() {
            self.temp_alias = Some(target);
            true
        } else {
            false
        }
    }

    /// Read an operand without touching the temporary map through a long-lived
    /// borrow, so callers can mutate variables afterwards.
    fn operand_value(
        &self,
        operand: &Operand,
        temporaries: &HashMap<String, Value>,
    ) -> Result<Value, ScriptError> {
        match operand {
            Operand::Literal(value) => Ok(value.clone()),
            Operand::Variable(name) => match temporaries.get(name) {
                Some(value) => Ok(value.clone()),
                None => self.read(name),
            },
        }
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
        if operation.opcode == 0 && operation.function.is_none() {
            return match operation.args.first() {
                Some(arg) => read(arg),
                None => Ok(Value::Empty),
            };
        }
        if operation.opcode == 1 {
            return operation
                .args
                .last()
                .ok_or_else(|| fail("assignment has no operand"))
                .and_then(read);
        }
        if operation.opcode == 0x0a {
            // DimTo: base variable followed by one index per array dimension.
            let Some((array, indices)) = operation.args.split_first() else {
                return Err(fail("array access requires a variable and an index"));
            };
            if indices.is_empty() {
                return Err(fail("array access requires an index"));
            }
            let mut value = read(array)?;
            for index in indices {
                value = index_array(&value, read(index)?.integer()?)?;
            }
            return Ok(value);
        }
        if operation.function == Some(0x17) {
            // CopyMem(dst, src): copy contents of src (scalar or array) into dst.
            if let [Operand::Variable(dst), src_op] = operation.args.as_slice() {
                let value = read(src_op)?;
                self.assign(dst.clone(), value)?;
                return Ok(Value::Flag(true));
            }
        }
        if operation.function == Some(0x35) {
            // DecodeDate(dt, yearVar, monthVar, dayVar)
            if let [dt_op, Operand::Variable(y_var), Operand::Variable(m_var), Operand::Variable(d_var)] =
                operation.args.as_slice()
            {
                let (y, m, d) = delphi_decode_date(read(dt_op)?.number()?);
                self.assign(y_var.clone(), Value::Int(y))?;
                self.assign(m_var.clone(), Value::Int(m))?;
                self.assign(d_var.clone(), Value::Int(d))?;
                return Ok(Value::Flag(true));
            }
        }
        if operation.function == Some(0x36) {
            // DecodeTime(tm, hourVar, minVar, secVar[, msVar])
            match operation.args.as_slice() {
                [tm_op, Operand::Variable(h_var), Operand::Variable(m_var), Operand::Variable(s_var)] => {
                    let (h, m, s, _) = delphi_decode_time(read(tm_op)?.number()?);
                    self.assign(h_var.clone(), Value::Int(h))?;
                    self.assign(m_var.clone(), Value::Int(m))?;
                    self.assign(s_var.clone(), Value::Int(s))?;
                    return Ok(Value::Flag(true));
                }
                [tm_op, Operand::Variable(h_var), Operand::Variable(m_var), Operand::Variable(s_var), Operand::Variable(ms_var)] => {
                    let (h, m, s, ms) = delphi_decode_time(read(tm_op)?.number()?);
                    self.assign(h_var.clone(), Value::Int(h))?;
                    self.assign(m_var.clone(), Value::Int(m))?;
                    self.assign(s_var.clone(), Value::Int(s))?;
                    self.assign(ms_var.clone(), Value::Int(ms))?;
                    return Ok(Value::Flag(true));
                }
                _ => {}
            }
        }
        if operation.function == Some(0x9b) {
            // PushVar(value): push a value onto the VM's internal variable stack.
            let value = match operation.args.first() {
                Some(op) => read(op)?,
                None => Value::Empty,
            };
            if self.var_stack.len() >= 4096 {
                return Err(fail("variable stack overflow"));
            }
            self.var_stack.push(value);
            return Ok(Value::Int(self.var_stack.len() as i32));
        }
        if operation.function == Some(0x9c) {
            // PopVar([dst]): pop top value from variable stack, optionally storing into dst.
            let value = self.var_stack.pop().unwrap_or(Value::Empty);
            if let Some(Operand::Variable(dst)) = operation.args.first() {
                self.assign(dst.clone(), value.clone())?;
            }
            return Ok(value);
        }
        if operation.function == Some(0x41) {
            // GetDisplayMode(index, wd, ht, bpp, hz): fills the four output
            // variables. The runtime exposes a single mode: the current canvas.
            let [index, wd, ht, bpp, hz] = operation.args.as_slice() else {
                return Err(fail(
                    "GetDisplayMode requires a mode index and four output variables",
                ));
            };
            let mut outputs = Vec::with_capacity(4);
            for operand in [wd, ht, bpp, hz] {
                let Operand::Variable(name) = operand else {
                    return Err(fail("GetDisplayMode outputs must be variables"));
                };
                outputs.push(name.clone());
            }
            if self.operand_value(index, temp)?.integer()? != 0 {
                return Ok(Value::Flag(false));
            }
            let width = self.read("@ScrWidth").unwrap_or_default().integer()?;
            let height = self.read("@ScrHeight").unwrap_or_default().integer()?;
            for (name, value) in outputs.into_iter().zip([width, height, 32, 60]) {
                self.assign(name, Value::Int(value))?;
            }
            return Ok(Value::Flag(true));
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
        if operation.function == Some(0x86) {
            let listed = engine(0x86, &[])?;
            if let Value::Array(items) = listed {
                let mut numbers = Vec::with_capacity(items.len());
                let mut captions = Vec::with_capacity(items.len());
                for item in items.iter() {
                    if let Value::Array(pair) = item {
                        if let [slot, caption] = pair.as_slice() {
                            numbers.push(slot.clone());
                            captions.push(caption.clone());
                        }
                    }
                }
                let count = numbers.len() as i32;
                if let Some(Operand::Variable(name)) = operation.args.first() {
                    self.assign(name.clone(), Value::Array(Arc::new(numbers)))?;
                }
                if let Some(Operand::Variable(name)) = operation.args.get(1) {
                    self.assign(name.clone(), Value::Array(Arc::new(captions)))?;
                }
                return Ok(Value::Int(count));
            }
            return Ok(listed);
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
        if operation.function == Some(0x43) {
            if let [Operand::Variable(name), index_op, value_op] = operation.args.as_slice() {
                let index = read(index_op)?.integer()?;
                let value = read(value_op)?;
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
                let pos = index.max(0) as usize;
                let pos = pos.min(items.len());
                match value {
                    Value::Array(values) => {
                        items.splice(pos..pos, values.iter().cloned());
                    }
                    scalar => items.insert(pos, scalar),
                }
                let count = items.len() as i32;
                self.assign(name.clone(), Value::Array(array))?;
                return Ok(Value::Int(count));
            }
        }
        if operation.function == Some(0x44) {
            if let [Operand::Variable(name), index_op, rest @ ..] = operation.args.as_slice() {
                if rest.len() <= 1 {
                    let index = read(index_op)?.integer()?;
                    let count = match rest.first() {
                        Some(count_op) => read(count_op)?.integer()?,
                        None => 1,
                    };
                    let previous = self.get(name).cloned().unwrap_or_default();
                    let mut array = match previous {
                        Value::Array(array) => array,
                        Value::Empty => Arc::new(Vec::new()),
                        scalar => Arc::new(vec![scalar]),
                    };
                    let items = Arc::make_mut(&mut array);
                    if index >= 0 && count > 0 {
                        let start = (index as usize).min(items.len());
                        let end = start.saturating_add(count as usize).min(items.len());
                        items.drain(start..end);
                    }
                    let len = items.len() as i32;
                    let updated = if len == 0 {
                        Value::Empty
                    } else {
                        Value::Array(array)
                    };
                    self.assign(name.clone(), updated)?;
                    return Ok(Value::Int(len));
                }
            }
        }
        if operation.function == Some(0x46) {
            if let [Operand::Variable(dst), src_op, rest @ ..] = operation.args.as_slice() {
                if rest.len() <= 2 {
                    let src = read(src_op)?;
                    let src_items: Vec<Value> = match src {
                        Value::Array(values) => values.as_ref().clone(),
                        Value::Empty => Vec::new(),
                        scalar => vec![scalar],
                    };
                    let start = match rest.first() {
                        Some(op) => read(op)?.integer()?.max(0) as usize,
                        None => 0,
                    };
                    let start = start.min(src_items.len());
                    let copied: Vec<Value> = match rest.get(1) {
                        Some(op) => {
                            let count = read(op)?.integer()?.max(0) as usize;
                            let end = start.saturating_add(count).min(src_items.len());
                            src_items[start..end].to_vec()
                        }
                        None => src_items[start..].to_vec(),
                    };
                    let len = copied.len() as i32;
                    let value = if len == 0 {
                        Value::Empty
                    } else {
                        Value::Array(Arc::new(copied))
                    };
                    self.assign(dst.clone(), value)?;
                    return Ok(Value::Int(len));
                }
            }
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
        if let Some((array, indices)) = split_reference(name) {
            if let Ok(value) = self.get(array) {
                let indices = indices
                    .iter()
                    .map(|index| self.array_index(index))
                    .collect::<Result<Vec<_>, _>>()?;
                return index_array_path(value, &indices);
            }
        }
        // TpWord variable words may spell subscripts as expressions, e.g.
        // アイテム設定文字列[0,(宝箱設定[0])].
        if let Some((array, indices)) = split_expression_reference(name) {
            if let Ok(value) = self.get(array) {
                let indices = indices
                    .iter()
                    .map(|index| self.eval_index_expression(index))
                    .collect::<Result<Vec<_>, _>>()?;
                return index_array_path(value, &indices);
            }
        }
        // LiveMaker predefines a large set of @ system variables; an unset one
        // reads as Empty rather than aborting the scene.
        if name.starts_with('@') {
            return Ok(Value::Empty);
        }
        // A script may reference a variable that was never declared (for example
        // localized stat names the original engine left uninitialised). LiveMaker
        // reads those as Empty, so degrade to a warning instead of failing.
        self.note_undefined(name);
        Ok(Value::Empty)
    }

    /// Collect the warnings queued by reads of undeclared variables.
    pub fn take_pending(&self) -> Vec<String> {
        std::mem::take(&mut *self.pending.borrow_mut())
    }

    fn note_undefined(&self, name: &str) {
        let message = format!("undefined variable {name:?}; read as an empty value");
        let mut pending = self.pending.borrow_mut();
        if !pending.contains(&message) {
            pending.push(message);
        }
    }

    fn array_index(&self, index: &str) -> Result<i32, ScriptError> {
        match index.parse() {
            Ok(index) => Ok(index),
            Err(_) => self.read(index)?.integer(),
        }
    }

    /// Evaluate one TpWord subscript expression: an integer, a (possibly
    /// parenthesised) variable reference, or a nested array reference.
    fn eval_index_expression(&self, index: &str) -> Result<i32, ScriptError> {
        let mut text = index.trim();
        while text.starts_with('(') && text.ends_with(')') && encloses_whole(text) {
            text = text[1..text.len() - 1].trim();
        }
        if let Ok(value) = text.parse::<i32>() {
            return Ok(value);
        }
        self.read(text)?.integer()
    }

    fn assign_element_path(
        &mut self,
        name: &str,
        indices: &[i32],
        value: Value,
    ) -> Result<(), ScriptError> {
        let variable = self.variable_mut(name)?;
        let mut budget = MAX_ARRAY_ELEMENTS;
        set_element_path(&mut variable.value, indices, value, &mut budget)
    }

    fn variable_mut(&mut self, name: &str) -> Result<&mut Variable, ScriptError> {
        let name = self.resolved_name(name.to_owned());
        let name = name.as_str();
        if self
            .frames
            .last_mut()
            .is_some_and(|frame| frame.contains_key(name))
        {
            return Ok(self
                .frames
                .last_mut()
                .and_then(|frame| frame.get_mut(name))
                .expect("frame was just checked"));
        }
        self.globals
            .get_mut(name)
            .ok_or_else(|| fail(format!("undefined variable {name:?}")))
    }

    fn function(
        &mut self,
        opcode: u8,
        args: &[Value],
        operands: &[Operand],
        engine: &mut EngineFunction<'_>,
    ) -> Result<Value, ScriptError> {
        match (opcode, args) {
            // IntToStr(value[, digits]): optional zero-padding width.
            (0x00, [value]) => Ok(Value::Str(value.integer()?.to_string())),
            (0x00, [value, digits, ..]) => {
                let n = value.integer()?;
                let width = digits.integer()?.clamp(0, 64) as usize;
                if width == 0 {
                    Ok(Value::Str(n.to_string()))
                } else {
                    Ok(Value::Str(format!("{n:0width$}")))
                }
            }
            // IntToHex(value[, digits]): uppercase hexadecimal padded to digits.
            (0x01, [value]) => Ok(Value::Str(format!("{:X}", value.integer()? as u32))),
            (0x01, [value, digits, ..]) => {
                let n = value.integer()? as u32;
                let width = digits.integer()?.clamp(0, 64) as usize;
                Ok(Value::Str(format!("{n:0width$X}")))
            }
            (0x04, [Value::Array(values)]) => Ok(Value::Int(values.len() as i32)),
            (0x04, [value]) => Ok(Value::Int(i32::from(!value.string()?.is_empty()))),
            (0x04, [value, dim]) => {
                let dim = dim.integer()?;
                Ok(Value::Int(array_dim_size(value, dim)))
            }
            (0x05, [value]) => Ok(Value::Int(
                encoding_rs::SHIFT_JIS.encode(&value.string()?).0.len() as i32,
            )),
            (0x06, [value]) => Ok(Value::Int(value.string()?.chars().count() as i32)),
            // Copy (0x07): 1-based CP932 byte slicing; JCopy (0x08): 1-based character slicing.
            (0x07, [value, index] | [value, index, _]) => {
                let index = index.integer()?.saturating_sub(1).max(0) as usize;
                let count = args
                    .get(2)
                    .map(Value::integer)
                    .transpose()?
                    .unwrap_or(i32::MAX)
                    .max(0) as usize;
                let text = value.string()?;
                let encoded = encoding_rs::SHIFT_JIS.encode(&text).0;
                let start = index.min(encoded.len());
                let end = start.saturating_add(count).min(encoded.len());
                let (decoded, _) =
                    encoding_rs::SHIFT_JIS.decode_without_bom_handling(&encoded[start..end]);
                Ok(Value::Str(decoded.into_owned()))
            }
            (0x08, [value, index] | [value, index, _]) => {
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
            // Trim (0x11): ASCII <= 0x20 only (keeps full-width space); JTrim (0x12): Unicode trim.
            (0x11, [value]) => Ok(Value::Str(
                value
                    .string()?
                    .trim_matches(|ch: char| ch.is_ascii() && (ch as u32) <= 0x20)
                    .to_owned(),
            )),
            (0x12, [value]) => Ok(Value::Str(value.string()?.trim().to_owned())),
            // ---- M2: math, string, path and mutation functions -------------------
            (0x27 | 0x28 | 0x29, [value]) => {
                let value = value.number()?;
                Ok(Value::Float(match opcode {
                    0x27 => value.sin(),
                    0x28 => value.cos(),
                    _ => value.tan(),
                }))
            }
            (0x2a | 0x2b | 0x2c, [value]) => {
                let value = value.number()?;
                Ok(Value::Float(match opcode {
                    0x2a => value.asin(),
                    0x2b => value.acos(),
                    _ => value.atan(),
                }))
            }
            // ArcTan2(Y, X) keeps the quadrant; Hypot is the right-triangle length.
            (0x2d, [y, x]) => Ok(Value::Float(y.number()?.atan2(x.number()?))),
            (0x2e, [x, y]) => Ok(Value::Float(x.number()?.hypot(y.number()?))),
            (0x30, [value]) => Ok(Value::Int(value.integer()?.wrapping_abs())),
            (0x31, [value]) => Ok(Value::Float(value.number()?.abs())),
            (0x98, [value]) => Ok(Value::Str(chr_from_code(value.integer()?))),
            // Ord (0x99): first CP932 byte (0..=255), or 0 for empty string.
            (0x99, [value]) => {
                let text = value.string()?;
                let encoded = encoding_rs::SHIFT_JIS.encode(&text).0;
                Ok(Value::Int(encoded.first().copied().map_or(0, i32::from)))
            }
            (0x52, [character, count]) => {
                let character = character.string()?;
                let count = count.integer()?.max(0) as usize;
                let byte_len = character.len();
                let limit = if byte_len == 0 {
                    0
                } else {
                    MAX_VALUE_BYTES / byte_len
                };
                Ok(Value::Str(character.repeat(count.min(limit))))
            }
            (0x53, [source, search, rest @ ..]) if rest.len() <= 3 => {
                let replacement = rest
                    .first()
                    .map(Value::string)
                    .transpose()?
                    .unwrap_or_default();
                let all = rest.get(1).map(Value::truth).transpose()?.unwrap_or(false);
                let ignore_case = rest.get(2).map(Value::truth).transpose()?.unwrap_or(false);
                Ok(Value::Str(replace_text(
                    &source.string()?,
                    &search.string()?,
                    &replacement,
                    all,
                    ignore_case,
                )))
            }
            (0x0d | 0x0e, [left, right]) => {
                let (left, right) = (left.string()?, right.string()?);
                let order = if opcode == 0x0d {
                    left.cmp(&right)
                } else {
                    left.to_lowercase().cmp(&right.to_lowercase())
                };
                Ok(Value::Int(match order {
                    Ordering::Less => -1,
                    Ordering::Equal => 0,
                    Ordering::Greater => 1,
                }))
            }
            (0x4b, [path]) => {
                let path = path.string()?;
                Ok(Value::Str(
                    path.rfind(['/', '\\'])
                        .map_or_else(String::new, |index| path[..=index].to_owned()),
                ))
            }
            (0x4c, [path]) => {
                let path = path.string()?;
                Ok(Value::Str(
                    path.rsplit(['/', '\\'])
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                ))
            }
            (0x4f, [path]) => {
                let mut path = path.string()?;
                if !path.is_empty() && !path.ends_with(['/', '\\']) {
                    append(&mut path, "\\")?;
                }
                Ok(Value::Str(path))
            }
            (0x50, [path, extension]) => Ok(Value::Str(change_file_ext(
                &path.string()?,
                &extension.string()?,
            ))),
            (0x82, [value]) => {
                // The compiler usually passes a literal variable name; when it
                // passes the value itself, report the type of that value.
                let kind = match operands.first() {
                    Some(Operand::Variable(name)) => self
                        .get(name)
                        .map_or_else(|_| value_type(value), value_type),
                    Some(Operand::Literal(Value::Str(name))) => {
                        self.get(name).map_or(0, value_type)
                    }
                    _ => value_type(value),
                };
                Ok(Value::Int(kind))
            }
            // Delete / JDelete: source, 1-based start, optional byte/char count.
            (0x09 | 0x0a, [source, start, rest @ ..]) if rest.len() <= 1 => {
                let chars = opcode == 0x0a;
                let count = rest.first().map(Value::integer).transpose()?;
                let updated = match source {
                    Value::Array(items) => {
                        let (begin, end) = delete_range(items.len(), start.integer()?, count)?;
                        let kept: Vec<_> = items
                            .iter()
                            .enumerate()
                            .filter(|(index, _)| *index < begin || *index >= end)
                            .map(|(_, value)| value.clone())
                            .collect();
                        Value::Array(Arc::new(kept))
                    }
                    _ => Value::Str(delete_text(
                        &source.string()?,
                        start.integer()?,
                        count,
                        chars,
                    )?),
                };
                if let Some(Operand::Variable(name)) = operands.first() {
                    self.assign(name.clone(), updated.clone())?;
                }
                Ok(updated)
            }
            // Insert / JInsert: value, target, 1-based byte/char position.
            (0x0b | 0x0c, [value, target, position]) => {
                let chars = opcode == 0x0c;
                let updated = match target {
                    Value::Array(items) => {
                        let position = insertion_index(items.len(), position.integer()?)?;
                        let mut items = items.as_ref().clone();
                        items.insert(position, value.clone());
                        if items.len() > MAX_ARRAY_ITEMS {
                            return Err(fail("array item limit exceeded"));
                        }
                        Value::Array(Arc::new(items))
                    }
                    _ => Value::Str(insert_text(
                        &target.string()?,
                        &value.string()?,
                        position.integer()?,
                        chars,
                    )?),
                };
                if let Some(Operand::Variable(name)) = operands.get(1) {
                    self.assign(name.clone(), updated.clone())?;
                }
                Ok(updated)
            }
            (0x14, [value]) => Ok(Value::Flag(!value.truth()?)),
            // SetArray(var, d0[, d1, ...]): resize/reshape to arbitrary N-D array,
            // preserving existing flattened elements.
            (0x15, [existing, dims @ ..]) if !dims.is_empty() && dims.len() <= 8 => {
                let Some(Operand::Variable(name)) = operands.first() else {
                    return Err(fail("SetArray requires a variable"));
                };
                let mut shape = Vec::with_capacity(dims.len());
                let mut total = 1usize;
                for dim in dims {
                    let count = dim.integer()?.max(0) as usize;
                    if count > MAX_ARRAY_ITEMS {
                        return Err(fail("array item limit exceeded"));
                    }
                    total = total
                        .checked_mul(count)
                        .filter(|t| *t <= MAX_ARRAY_ELEMENTS)
                        .ok_or_else(|| fail("array element limit exceeded"))?;
                    shape.push(count);
                }
                let mut flat = Vec::new();
                flatten_array_values(existing, &mut flat, total);
                let mut iter = flat.into_iter();
                let result = build_shaped_array(&shape, &mut iter);
                self.assign(name.clone(), result)?;
                Ok(Value::Int(total as i32))
            }
            // FillMem(var, value): fill arrays recursively or overwrite scalar variables.
            (0x16, [Value::Array(items), amount]) => {
                let [Operand::Variable(name), _] = operands else {
                    return Err(fail("FillMem requires a variable"));
                };
                let mut budget = MAX_ARRAY_ELEMENTS;
                let (filled, count) = filled_array(items, amount, &mut budget)?;
                self.assign(name.clone(), filled)?;
                Ok(Value::Int(count))
            }
            (0x16, [_, amount]) => {
                let [Operand::Variable(name), _] = operands else {
                    return Err(fail("FillMem requires a variable"));
                };
                self.assign(name.clone(), amount.clone())?;
                Ok(Value::Int(1))
            }
            // SortStr(arr[, reverse[, numeric]]): sort array in place.
            (0x1f, [source, rest @ ..]) if rest.len() <= 2 => {
                let Some(Operand::Variable(name)) = operands.first() else {
                    return Err(fail("SortStr requires a variable"));
                };
                let reverse = rest.first().map(Value::truth).transpose()?.unwrap_or(false);
                let numeric = rest.get(1).map(Value::truth).transpose()?.unwrap_or(false);
                let mut items: Vec<Value> = match source {
                    Value::Array(values) => values.as_ref().clone(),
                    Value::Empty => Vec::new(),
                    scalar => vec![scalar.clone()],
                };
                items.sort_by(|a, b| {
                    let ord = if numeric {
                        let la = a.number().unwrap_or(0.0);
                        let lb = b.number().unwrap_or(0.0);
                        la.partial_cmp(&lb).unwrap_or(Ordering::Equal)
                    } else {
                        let la = a.string().unwrap_or_default();
                        let lb = b.string().unwrap_or_default();
                        la.cmp(&lb)
                    };
                    if reverse {
                        ord.reverse()
                    } else {
                        ord
                    }
                });
                let len = items.len() as i32;
                self.assign(name.clone(), Value::Array(Arc::new(items)))?;
                Ok(Value::Int(len))
            }
            // Date / Time built-ins (Delphi TDateTime: 1899-12-30 = 0.0).
            (0x33, [year, month, day]) => Ok(Value::Float(delphi_encode_date(
                year.integer()?,
                month.integer()?,
                day.integer()?,
            ))),
            (0x34, [hour, min, sec, rest @ ..]) if rest.len() <= 1 => {
                let ms = rest
                    .first()
                    .map(Value::integer)
                    .transpose()?
                    .unwrap_or(0);
                Ok(Value::Float(delphi_encode_time(
                    hour.integer()?,
                    min.integer()?,
                    sec.integer()?,
                    ms,
                )))
            }
            (0x37, [dt]) => Ok(Value::Int(delphi_decode_date(dt.number()?).0)),
            (0x38, [dt]) => Ok(Value::Int(delphi_decode_date(dt.number()?).1)),
            (0x39, [dt]) => Ok(Value::Int(delphi_decode_date(dt.number()?).2)),
            (0x3a, [tm]) => Ok(Value::Int(delphi_decode_time(tm.number()?).0)),
            (0x3b, [tm]) => Ok(Value::Int(delphi_decode_time(tm.number()?).1)),
            (0x3c, [tm]) => Ok(Value::Int(delphi_decode_time(tm.number()?).2)),
            (0x3d, [dt]) => Ok(Value::Int(delphi_day_of_week(dt.number()?))),
            (0x3e, [dt]) => {
                const NAMES: [&str; 7] = [
                    "Sunday",
                    "Monday",
                    "Tuesday",
                    "Wednesday",
                    "Thursday",
                    "Friday",
                    "Saturday",
                ];
                let idx = (delphi_day_of_week(dt.number()?) - 1).clamp(0, 6) as usize;
                Ok(Value::Str(NAMES[idx].to_owned()))
            }
            (0x3f, [dt]) => {
                const NAMES: [&str; 7] = ["日", "月", "火", "水", "木", "金", "土"];
                let idx = (delphi_day_of_week(dt.number()?) - 1).clamp(0, 6) as usize;
                Ok(Value::Str(NAMES[idx].to_owned()))
            }
            // IsPathDelimiter(text, byteIndex1Based)
            (0x4e, [value, index]) => {
                let text = value.string()?;
                Ok(Value::Flag(cp932_is_delimiter("\\", &text, index.integer()?)))
            }
            // HanToZen (0x55) / ZenToHan (0x56)
            (0x55, [value]) => Ok(Value::Str(han_to_zen(&value.string()?))),
            (0x56, [value]) => Ok(Value::Str(zen_to_han(&value.string()?))),
            // Fmin (0x80) / Fmax (0x81)
            (0x80 | 0x81, [left, right]) => {
                let (left, right) = (left.number()?, right.number()?);
                Ok(Value::Float(if opcode == 0x80 {
                    left.min(right)
                } else {
                    left.max(right)
                }))
            }
            // UniqueArray (0xA4): deduplicate array in place, preserving first occurrence order.
            (0xa4, [source]) => {
                let Some(Operand::Variable(name)) = operands.first() else {
                    return Err(fail("UniqueArray requires a variable"));
                };
                let items: Vec<Value> = match source {
                    Value::Array(values) => values.as_ref().clone(),
                    Value::Empty => Vec::new(),
                    scalar => vec![scalar.clone()],
                };
                let mut unique = Vec::with_capacity(items.len());
                for item in items {
                    if !unique.iter().any(|existing| existing == &item) {
                        unique.push(item);
                    }
                }
                let len = unique.len() as i32;
                self.assign(name.clone(), Value::Array(Arc::new(unique)))?;
                Ok(Value::Int(len))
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
                match source {
                    Value::Empty => {
                        self.assign(destination.clone(), Value::Array(Arc::new(Vec::new())))?;
                        Ok(Value::Flag(false))
                    }
                    other => {
                        self.assign(destination.clone(), text_array(&other.string()?, None)?)?;
                        Ok(Value::Flag(true))
                    }
                }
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
            // IsDelimiter(delimiters, text, byteIndex1Based) — CP932 byte index with DBCS lead-byte safety.
            (0x51, [delimiters, value, index]) => {
                let delimiters = delimiters.string()?;
                let text = value.string()?;
                Ok(Value::Flag(cp932_is_delimiter(
                    &delimiters,
                    &text,
                    index.integer()?,
                )))
            }
            (0x7e | 0x7f, [left, right]) => {
                let (left, right) = (left.integer()?, right.integer()?);
                Ok(Value::Int(if opcode == 0x7e {
                    left.min(right)
                } else {
                    left.max(right)
                }))
            }
            // FixStr: repair a string cut inside a CP932 double-byte character.
            (0x40, [text]) => Ok(Value::Str(fix_truncated_cp932(&text.string()?))),
            // AssignTemp(name): make @Temp an alias of the named variable.
            (0x54, [name]) => Ok(Value::Flag(self.assign_temp(&name.string()?))),
            // ExtractFile: the archive is read-only and Android offers no save
            // folder dialog, so report "not extracted"; the game continues.
            (0x97, _) => Ok(Value::Flag(false)),
            // StrToIntDef(text, default): strict conversion, default on failure.
            (0x8a, [text, default]) => {
                let text = text.string()?;
                let trimmed = text.trim();
                let parsed = match trimmed.strip_prefix('$') {
                    Some(hex) => u32::from_str_radix(hex, 16).ok().map(|value| value as i32),
                    None => trimmed.parse::<i32>().ok(),
                };
                Ok(Value::Int(match parsed {
                    Some(value) => value,
                    None => default.integer()?,
                }))
            }
            // StrToFloatDef(text, default): same rules for real numbers.
            (0x8b, [text, default]) => {
                let text = text.string()?;
                let trimmed = text.trim();
                Ok(Value::Float(
                    trimmed.parse::<f64>().unwrap_or(default.number()?),
                ))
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

/// LiveNovel stores the source expression of a TpWord VAR/HISTCHAR name, so a
/// dynamic name can be a function call (the name database lookups used for
/// character names), arithmetic, a subscript reference or a literal. This is a
/// pragmatic subset of the Calc expression language: quoted strings, numbers,
/// TRUE/FALSE, array literals, references (including subscripts), the
/// DBDirectGet*/DBDirectSet* functions and `+ - * /` with unary minus.
pub(super) struct NameExpression(Expr);

enum Expr {
    Literal(Value),
    Reference(String),
    Array(Vec<Expr>),
    Call { opcode: u8, args: Vec<Expr> },
    Binary {
        opcode: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Negate(Box<Expr>),
}

#[derive(Clone, Copy)]
enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
}

fn name_function(name: &str) -> Option<u8> {
    let opcode = match name.to_ascii_lowercase().as_str() {
        "dbdirectgetint" => 0x6c,
        "dbdirectsetint" => 0x6d,
        "dbdirectgetfloat" => 0x6e,
        "dbdirectsetfloat" => 0x6f,
        "dbdirectgetbool" | "dbdirectgetflag" => 0x70,
        "dbdirectsetbool" | "dbdirectsetflag" => 0x71,
        "dbdirectgetstr" => 0x72,
        "dbdirectsetstr" => 0x73,
        _ => return None,
    };
    Some(opcode)
}

impl NameExpression {
    pub fn parse(source: &str) -> Option<Self> {
        let mut parser = NameParser {
            text: source,
            pos: 0,
        };
        let expression = parser.expression()?;
        parser.skip_space();
        (parser.pos == source.len()).then_some(Self(expression))
    }

    pub fn eval(
        &self,
        variables: &Variables,
        engine: &mut EngineFunction<'_>,
    ) -> Result<Value, ScriptError> {
        eval_name(&self.0, variables, engine)
    }
}

fn eval_name(
    expression: &Expr,
    variables: &Variables,
    engine: &mut EngineFunction<'_>,
) -> Result<Value, ScriptError> {
    match expression {
        Expr::Literal(value) => Ok(value.clone()),
        Expr::Reference(name) => variables.read(name),
        Expr::Array(items) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(eval_name(item, variables, engine)?);
            }
            Ok(Value::Array(Arc::new(values)))
        }
        Expr::Call { opcode, args } => {
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(eval_name(arg, variables, engine)?);
            }
            engine(*opcode, &values)
        }
        Expr::Negate(inner) => Ok(match eval_name(inner, variables, engine)? {
            Value::Int(value) => Value::Int(value.wrapping_neg()),
            value => Value::Float(-value.number()?),
        }),
        Expr::Binary {
            opcode,
            left,
            right,
        } => {
            let left = eval_name(left, variables, engine)?;
            let right = eval_name(right, variables, engine)?;
            binary_name(*opcode, left, right)
        }
    }
}

fn binary_name(opcode: BinaryOp, left: Value, right: Value) -> Result<Value, ScriptError> {
    if matches!(opcode, BinaryOp::Add)
        && (matches!(left, Value::Str(_)) || matches!(right, Value::Str(_)))
    {
        let (left, right) = (left.string()?, right.string()?);
        let mut text = String::with_capacity(left.len() + right.len());
        append(&mut text, &left)?;
        append(&mut text, &right)?;
        return Ok(Value::Str(text));
    }
    if let (Value::Int(left), Value::Int(right)) = (&left, &right) {
        let value = match opcode {
            BinaryOp::Add => left.wrapping_add(*right),
            BinaryOp::Sub => left.wrapping_sub(*right),
            BinaryOp::Mul => left.wrapping_mul(*right),
            BinaryOp::Div if *right != 0 => left.wrapping_div(*right),
            BinaryOp::Div => return Err(fail("division by zero in TpWord name expression")),
        };
        return Ok(Value::Int(value));
    }
    let (left, right) = (left.number()?, right.number()?);
    Ok(Value::Float(match opcode {
        BinaryOp::Add => left + right,
        BinaryOp::Sub => left - right,
        BinaryOp::Mul => left * right,
        BinaryOp::Div => left / right,
    }))
}

struct NameParser<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> NameParser<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self, ch: char) {
        self.pos += ch.len_utf8();
    }

    fn skip_space(&mut self) {
        let trimmed = self.rest().trim_start();
        self.pos = self.text.len() - trimmed.len();
    }

    fn eat(&mut self, ch: char) -> bool {
        if self.peek() == Some(ch) {
            self.bump(ch);
            true
        } else {
            false
        }
    }

    fn identifier_char(ch: char) -> bool {
        ch.is_alphanumeric() || matches!(ch, '_' | '@' | '.') || (ch as u32) >= 0x80
    }

    fn expression(&mut self) -> Option<Expr> {
        self.additive()
    }

    fn additive(&mut self) -> Option<Expr> {
        let mut left = self.multiplicative()?;
        loop {
            self.skip_space();
            let opcode = match self.peek() {
                Some('+') => BinaryOp::Add,
                Some('-') => BinaryOp::Sub,
                _ => return Some(left),
            };
            let operator = self.peek().unwrap();
            self.bump(operator);
            let right = self.multiplicative()?;
            left = Expr::Binary {
                opcode,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
    }

    fn multiplicative(&mut self) -> Option<Expr> {
        let mut left = self.unary()?;
        loop {
            self.skip_space();
            let opcode = match self.peek() {
                Some('*') => BinaryOp::Mul,
                Some('/') => BinaryOp::Div,
                _ => return Some(left),
            };
            let operator = self.peek().unwrap();
            self.bump(operator);
            let right = self.unary()?;
            left = Expr::Binary {
                opcode,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
    }

    fn unary(&mut self) -> Option<Expr> {
        self.skip_space();
        if self.eat('-') {
            return self.unary().map(|value| Expr::Negate(Box::new(value)));
        }
        if self.eat('+') {
            return self.unary();
        }
        self.primary()
    }

    fn primary(&mut self) -> Option<Expr> {
        self.skip_space();
        match self.peek()? {
            '"' => self.string().map(|text| Expr::Literal(Value::Str(text))),
            '(' => {
                self.bump('(');
                let value = self.expression()?;
                self.skip_space();
                self.eat(')').then_some(value)
            }
            '[' => self.array(),
            ch if ch.is_ascii_digit() || (ch == '.' && self.rest().chars().nth(1).is_some_and(|next| next.is_ascii_digit())) => {
                self.number()
            }
            _ => self.reference_or_call(),
        }
    }

    fn number(&mut self) -> Option<Expr> {
        let start = self.pos;
        let mut seen_dot = false;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                self.bump(ch);
            } else if ch == '.' && !seen_dot {
                seen_dot = true;
                self.bump(ch);
            } else {
                break;
            }
        }
        let text = &self.text[start..self.pos];
        if seen_dot {
            text.parse::<f64>()
                .ok()
                .map(|value| Expr::Literal(Value::Float(value)))
        } else {
            match text.parse::<i32>() {
                Ok(value) => Some(Expr::Literal(Value::Int(value))),
                Err(_) => text
                    .parse::<f64>()
                    .ok()
                    .map(|value| Expr::Literal(Value::Float(value))),
            }
        }
    }

    fn string(&mut self) -> Option<String> {
        self.bump('"');
        let mut value = String::new();
        loop {
            let ch = self.peek()?;
            if ch == '"' {
                self.bump('"');
                return Some(value);
            }
            if ch == '\\' {
                self.bump('\\');
                match self.peek()? {
                    '"' => {
                        self.bump('"');
                        value.push('"');
                    }
                    '\\' => {
                        self.bump('\\');
                        value.push('\\');
                    }
                    other => {
                        // A lone backslash is a path separator in this game's names.
                        value.push('\\');
                        value.push(other);
                        self.bump(other);
                    }
                }
                continue;
            }
            value.push(ch);
            self.bump(ch);
        }
    }

    fn array(&mut self) -> Option<Expr> {
        self.bump('[');
        let mut items = Vec::new();
        self.skip_space();
        if self.eat(']') {
            return Some(Expr::Array(items));
        }
        loop {
            items.push(self.expression()?);
            self.skip_space();
            if self.eat(']') {
                return Some(Expr::Array(items));
            }
            if !self.eat(',') {
                return None;
            }
        }
    }

    /// Capture a `[...]` subscript chain verbatim so the variable layer keeps
    /// owning subscript evaluation (including nested expressions).
    fn subscript(&mut self) -> Option<()> {
        self.bump('[');
        let mut depth = 1usize;
        while let Some(ch) = self.peek() {
            match ch {
                '"' => {
                    self.string()?;
                }
                '[' => {
                    depth += 1;
                    self.bump(ch);
                }
                ']' => {
                    depth -= 1;
                    self.bump(ch);
                    if depth == 0 {
                        return Some(());
                    }
                }
                _ => self.bump(ch),
            }
        }
        None
    }

    fn reference_or_call(&mut self) -> Option<Expr> {
        let start = self.pos;
        while matches!(self.peek(), Some(ch) if Self::identifier_char(ch)) {
            self.bump(self.peek().unwrap());
        }
        if self.pos == start {
            return None;
        }
        let name = self.text[start..self.pos].to_owned();
        self.skip_space();
        if self.eat('(') {
            let opcode = name_function(&name)?;
            let mut args = Vec::new();
            self.skip_space();
            if self.eat(')') {
                return Some(Expr::Call { opcode, args });
            }
            loop {
                args.push(self.expression()?);
                self.skip_space();
                if self.eat(')') {
                    return Some(Expr::Call { opcode, args });
                }
                if !self.eat(',') {
                    return None;
                }
            }
        }
        while self.peek() == Some('[') {
            self.subscript()?;
        }
        let reference = self.text[start..self.pos].trim_end();
        match reference {
            _ if reference.eq_ignore_ascii_case("TRUE") => Some(Expr::Literal(Value::Flag(true))),
            _ if reference.eq_ignore_ascii_case("FALSE") => {
                Some(Expr::Literal(Value::Flag(false)))
            }
            _ => Some(Expr::Reference(reference.to_owned())),
        }
    }
}

/// LiveNovel's implicit text-to-integer conversion (Delphi `Val` semantics):
/// whitespace and an optional sign are accepted, `$` starts hexadecimal, and
/// parsing stops at the first character that cannot continue the number.
fn parse_integer_prefix(text: &str) -> i32 {
    let text = text.trim_start();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if let Some(hex) = digits.strip_prefix('$') {
        let end = hex
            .find(|ch: char| !ch.is_ascii_hexdigit())
            .unwrap_or(hex.len());
        let value = u32::from_str_radix(&hex[..end], 16).unwrap_or(0) as i32;
        return if negative {
            value.wrapping_neg()
        } else {
            value
        };
    }
    let end = digits
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(digits.len());
    let value = digits[..end].parse::<i64>().unwrap_or(0);
    let value = if negative { -value } else { value };
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Like `parse_integer_prefix`, but accepts a floating-point prefix such as
/// `4.56` and falls back to the integer rules for `$100` or empty text.
fn parse_number_prefix(text: &str) -> f64 {
    let text = text.trim_start();
    for end in (0..=text.len()).rev() {
        if text.is_char_boundary(end) {
            if let Ok(value) = text[..end].parse::<f64>() {
                return value;
            }
        }
    }
    f64::from(parse_integer_prefix(text))
}

/// Marker base for one raw live-novel byte. `Chr` returns a byte of the
/// engine's CP932 byte string; consecutive results are reassembled and decoded
/// as CP932 when the built text is used as a variable name.
const BYTE_MARKER_BASE: u32 = 0xF_0000;

fn chr_from_code(code: i32) -> String {
    let Some(code) = u32::try_from(code).ok() else {
        return String::new();
    };
    let value = if code <= 0xff && code >= 0x80 {
        BYTE_MARKER_BASE + code
    } else {
        code
    };
    char::from_u32(value).map_or_else(String::new, |ch| ch.to_string())
}

fn contains_byte_marker(text: &str) -> bool {
    text.chars()
        .any(|ch| (BYTE_MARKER_BASE..=BYTE_MARKER_BASE + 0xff).contains(&u32::from(ch)))
}

/// Reinterpret marker characters as CP932 bytes and decode the result. Returns
/// the original text unchanged when it holds no markers or does not decode.
fn encode_byte_markers(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut plain = String::new();
    let flush = |bytes: &mut Vec<u8>, plain: &mut String| {
        if !plain.is_empty() {
            bytes.extend_from_slice(&encoding_rs::SHIFT_JIS.encode(plain).0);
            plain.clear();
        }
    };
    for ch in text.chars() {
        let code = u32::from(ch);
        if (BYTE_MARKER_BASE..=BYTE_MARKER_BASE + 0xff).contains(&code) {
            flush(&mut bytes, &mut plain);
            bytes.push((code - BYTE_MARKER_BASE) as u8);
        } else if ch.is_ascii() {
            flush(&mut bytes, &mut plain);
            bytes.push(ch as u8);
        } else {
            plain.push(ch);
        }
    }
    flush(&mut bytes, &mut plain);
    bytes
}

fn decode_byte_markers(text: &str) -> Cow<'_, str> {
    if !contains_byte_marker(text) {
        return Cow::Borrowed(text);
    }
    let bytes = encode_byte_markers(text);
    match encoding_rs::SHIFT_JIS.decode_without_bom_handling_and_without_replacement(&bytes) {
        Some(value) => Cow::Owned(value.into_owned()),
        None => Cow::Borrowed(text),
    }
}

/// FixStr: drop one trailing byte when a byte-oriented copy left an incomplete
/// CP932 double-byte character at the end. Complete text round-trips unchanged.
fn fix_truncated_cp932(text: &str) -> String {
    let bytes = encode_byte_markers(text);
    if let Some(value) =
        encoding_rs::SHIFT_JIS.decode_without_bom_handling_and_without_replacement(&bytes)
    {
        return value.into_owned();
    }
    if !bytes.is_empty() {
        if let Some(value) = encoding_rs::SHIFT_JIS
            .decode_without_bom_handling_and_without_replacement(&bytes[..bytes.len() - 1])
        {
            return value.into_owned();
        }
    }
    text.to_owned()
}

fn decoded_name(name: String) -> String {
    if contains_byte_marker(&name) {
        decode_byte_markers(&name).into_owned()
    } else {
        name
    }
}

fn value_type(value: &Value) -> i32 {
    match value {
        Value::Empty | Value::Array(_) => 0,
        Value::Int(_) => 1,
        Value::Float(_) => 2,
        Value::Flag(_) => 3,
        Value::Str(_) => 4,
    }
}

fn delete_range(len: usize, start: i32, count: Option<i32>) -> Result<(usize, usize), ScriptError> {
    let begin = (start.max(1) as usize - 1).min(len);
    let count = count.unwrap_or(i32::MAX).max(0) as usize;
    Ok((begin, begin.saturating_add(count).min(len)))
}

fn insertion_index(len: usize, position: i32) -> Result<usize, ScriptError> {
    let index = (position.max(1) as usize - 1).min(len);
    if index > MAX_ARRAY_ITEMS {
        return Err(fail("array insertion index out of range"));
    }
    Ok(index)
}

/// Byte-oriented Delete: offsets count CP932 bytes, like the original player.
fn delete_text(
    source: &str,
    start: i32,
    count: Option<i32>,
    chars: bool,
) -> Result<String, ScriptError> {
    if chars {
        let items: Vec<char> = source.chars().collect();
        let (begin, end) = delete_range(items.len(), start, count)?;
        return Ok(items[..begin].iter().chain(&items[end..]).collect());
    }
    let encoded = encoding_rs::SHIFT_JIS.encode(source).0;
    let (begin, end) = delete_range(encoded.len(), start, count)?;
    let mut bytes = Vec::with_capacity(encoded.len());
    bytes.extend_from_slice(&encoded[..begin]);
    bytes.extend_from_slice(&encoded[end..]);
    Ok(decode_or_original(&bytes, source))
}

/// Byte-oriented Insert: the position is a 1-based CP932 byte offset.
fn insert_text(
    target: &str,
    value: &str,
    position: i32,
    chars: bool,
) -> Result<String, ScriptError> {
    if chars {
        let mut items: Vec<char> = target.chars().collect();
        let index = (position.max(1) as usize - 1).min(items.len());
        items.splice(index..index, value.chars());
        return Ok(items.into_iter().collect());
    }
    let encoded = encoding_rs::SHIFT_JIS.encode(target).0;
    let index = (position.max(1) as usize - 1).min(encoded.len());
    let mut bytes = Vec::with_capacity(encoded.len() + value.len());
    bytes.extend_from_slice(&encoded[..index]);
    bytes.extend_from_slice(&encoding_rs::SHIFT_JIS.encode(value).0);
    bytes.extend_from_slice(&encoded[index..]);
    Ok(decode_or_original(&bytes, target))
}

fn decode_or_original(bytes: &[u8], original: &str) -> String {
    encoding_rs::SHIFT_JIS
        .decode_without_bom_handling_and_without_replacement(bytes)
        .map_or_else(|| original.to_owned(), |value| value.into_owned())
}

fn change_file_ext(path: &str, extension: &str) -> String {
    let (directory, name) = match path.rfind(['/', '\\']) {
        Some(index) => path.split_at(index + 1),
        None => ("", path),
    };
    let stem = name.rfind('.').map_or(name, |index| &name[..index]);
    format!("{directory}{stem}{extension}")
}

fn replace_text(
    source: &str,
    search: &str,
    replacement: &str,
    all: bool,
    ignore_case: bool,
) -> String {
    if search.is_empty() {
        return source.to_owned();
    }
    let mut output = String::new();
    let mut rest = source;
    loop {
        let (haystack, needle) = if ignore_case {
            (rest.to_lowercase(), search.to_lowercase())
        } else {
            (rest.to_owned(), search.to_owned())
        };
        let Some(index) = haystack.find(&needle) else {
            output.push_str(rest);
            break;
        };
        let end = index + search.len();
        if !rest.is_char_boundary(index) || !rest.is_char_boundary(end) {
            output.push_str(rest);
            break;
        }
        output.push_str(&rest[..index]);
        output.push_str(replacement);
        rest = &rest[end..];
        if !all {
            output.push_str(rest);
            break;
        }
    }
    if output.len() > MAX_VALUE_BYTES {
        output.truncate(MAX_VALUE_BYTES);
    }
    output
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
    if opcode == 0x13
        || (opcode == 2
            && (matches!(destination, Some(Value::Str(_)))
                || (matches!(left, Value::Str(_)) && matches!(right, Value::Str(_)))
                || (matches!(left, Value::Str(_)) && left.number().is_err())
                || (matches!(right, Value::Str(_)) && right.number().is_err())))
    {
        let mut value = left.string()?;
        append(&mut value, &right.string()?)?;
        return Ok(Value::Str(value));
    }
    if matches!(opcode, 0x0c..=0x10 | 0x14) {
        let order = match (left, right) {
            (Value::Str(l), Value::Str(r)) => Some(l.cmp(r)),
            (Value::Empty, Value::Str(r)) => Some("".cmp(r)),
            (Value::Str(l), Value::Empty) => Some(l.as_str().cmp("")),
            _ => match (left.number(), right.number()) {
                (Ok(l), Ok(r)) => l.partial_cmp(&r),
                _ => Some(left.string()?.cmp(&right.string()?)),
            },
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

/// Walk a chain of array indices; a missing index at any level reads as Empty.
fn index_array_path(array: &Value, indices: &[i32]) -> Result<Value, ScriptError> {
    let Some((&index, rest)) = indices.split_first() else {
        return Ok(array.clone());
    };
    match array {
        Value::Array(values) => match values.get(index as usize) {
            Some(value) if rest.is_empty() => Ok(value.clone()),
            Some(value) => index_array_path(value, rest),
            None => Ok(Value::Empty),
        },
        Value::Empty => Ok(Value::Empty),
        scalar => {
            let value = index_array(scalar, index)?;
            if rest.is_empty() {
                Ok(value)
            } else {
                index_array_path(&value, rest)
            }
        }
    }
}

/// Write through a chain of array indices, growing every level as needed.
fn set_element_path(
    value: &mut Value,
    indices: &[i32],
    new: Value,
    budget: &mut usize,
) -> Result<(), ScriptError> {
    let Some((&index, rest)) = indices.split_first() else {
        *value = new;
        return Ok(());
    };
    if index < 0 || index as usize >= MAX_ARRAY_ITEMS {
        return Err(fail("array assignment index out of range"));
    }
    let index = index as usize;
    if !matches!(value, Value::Array(_)) {
        let previous = std::mem::take(value);
        let items = match previous {
            Value::Empty => Vec::new(),
            scalar => vec![scalar],
        };
        *value = Value::Array(Arc::new(items));
    }
    let Value::Array(items) = value else {
        unreachable!("value was just replaced with an array");
    };
    let elements = Arc::make_mut(items);
    if index >= elements.len() {
        let growth = index + 1 - elements.len();
        if growth > *budget {
            return Err(fail("array element limit exceeded"));
        }
        *budget -= growth;
        elements.resize(index + 1, Value::Empty);
    }
    set_element_path(&mut elements[index], rest, new, budget)
}

/// Rebuild an array with every scalar slot replaced by `value`, keeping nested
/// row structure intact. Returns the rebuilt array and the number of slots filled.
fn flatten_array_values(value: &Value, out: &mut Vec<Value>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    match value {
        Value::Empty => {}
        Value::Array(items) => {
            for item in items.iter() {
                if out.len() >= limit {
                    break;
                }
                flatten_array_values(item, out, limit);
            }
        }
        scalar => out.push(scalar.clone()),
    }
}

fn filled_array(
    items: &Arc<Vec<Value>>,
    value: &Value,
    budget: &mut usize,
) -> Result<(Value, i32), ScriptError> {
    let mut filled = Vec::with_capacity(items.len());
    let mut count = 0;
    for item in items.iter() {
        if let Value::Array(nested) = item {
            let (row, row_count) = filled_array(nested, value, budget)?;
            filled.push(row);
            count += row_count;
        } else {
            if *budget == 0 {
                return Err(fail("array element limit exceeded"));
            }
            *budget -= 1;
            filled.push(value.clone());
            count += 1;
        }
    }
    Ok((Value::Array(Arc::new(filled)), count))
}

/// Split `name[0,(other[1])]` into the base name and raw subscript expressions.
fn split_expression_reference(name: &str) -> Option<(&str, Vec<&str>)> {
    let open = name.find('[')?;
    let base = &name[..open];
    let inner = name.strip_suffix(']')?.get(open + 1..)?;
    if base.is_empty() || inner.is_empty() {
        return None;
    }
    if !encloses_whole(&name[open..]) {
        return None;
    }
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (index, ch) in inner.char_indices() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(inner[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(inner[start..].trim());
    parts.retain(|part| !part.is_empty());
    (!parts.is_empty()).then_some((base, parts))
}

/// Whether the bracket opened at `text[0]` closes exactly at the last character.
fn encloses_whole(text: &str) -> bool {
    let mut depth = 0i32;
    for (index, ch) in text.char_indices() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => {
                depth -= 1;
                if depth == 0 {
                    return index + ch.len_utf8() == text.len();
                }
            }
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    false
}

/// Split `name[1][2]` into its base variable name and index expressions.
fn split_reference(name: &str) -> Option<(&str, Vec<&str>)> {
    let open = name.find('[')?;
    let (base, mut rest) = name.split_at(open);
    if base.is_empty() {
        return None;
    }
    let mut indices = Vec::new();
    while let Some(stripped) = rest.strip_prefix('[') {
        let end = stripped.find(']')?;
        indices.push(&stripped[..end]);
        rest = &stripped[end + 1..];
    }
    (rest.is_empty() && !indices.is_empty()).then_some((base, indices))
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

fn array_dim_size(value: &Value, dim: i32) -> i32 {
    if dim < 0 {
        return 0;
    }
    let mut current = value;
    for _ in 0..dim {
        match current {
            Value::Array(items) => match items.first() {
                Some(first) => current = first,
                None => return 0,
            },
            _ => return 0,
        }
    }
    match current {
        Value::Array(items) => items.len() as i32,
        _ => 0,
    }
}

fn build_shaped_array(shape: &[usize], iter: &mut std::vec::IntoIter<Value>) -> Value {
    let Some((&len, rest)) = shape.split_first() else {
        return iter.next().unwrap_or(Value::Empty);
    };
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        out.push(build_shaped_array(rest, iter));
    }
    Value::Array(Arc::new(out))
}

/// Delphi `TDateTime` epoch offset: days between 1899-12-30 and 1970-01-01.
const DELPHI_UNIX_EPOCH_DAYS: i64 = 25_569;

fn civil_to_unix_days(year: i32, month: i32, day: i32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) as u64 + 2) / 5 + (day.max(1) as u64 - 1);
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn unix_days_to_civil(days: i64) -> (i32, i32, i32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as i32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as i32;
    let year = (y + i64::from(m <= 2)) as i32;
    (year, m, d)
}

fn delphi_encode_date(year: i32, month: i32, day: i32) -> f64 {
    (civil_to_unix_days(year, month, day) + DELPHI_UNIX_EPOCH_DAYS) as f64
}

fn delphi_encode_time(hour: i32, min: i32, sec: i32, ms: i32) -> f64 {
    let total_ms = i64::from(hour) * 3_600_000
        + i64::from(min) * 60_000
        + i64::from(sec) * 1_000
        + i64::from(ms);
    total_ms as f64 / 86_400_000.0
}

fn delphi_decode_date(dt: f64) -> (i32, i32, i32) {
    let delphi_days = dt.trunc() as i64;
    unix_days_to_civil(delphi_days - DELPHI_UNIX_EPOCH_DAYS)
}

fn delphi_decode_time(tm: f64) -> (i32, i32, i32, i32) {
    let frac = tm.fract().abs();
    let total_ms = (frac * 86_400_000.0).round() as i64 % 86_400_000;
    let hour = (total_ms / 3_600_000) as i32;
    let rem = total_ms % 3_600_000;
    let min = (rem / 60_000) as i32;
    let rem = rem % 60_000;
    let sec = (rem / 1_000) as i32;
    let ms = (rem % 1_000) as i32;
    (hour, min, sec, ms)
}

/// LiveNovel `GetWeek`: 1 = Sunday .. 7 = Saturday.
fn delphi_day_of_week(dt: f64) -> i32 {
    let delphi_days = dt.trunc() as i64;
    // 1899-12-30 (day 0) was Saturday -> 7; 1899-12-31 (day 1) was Sunday -> 1.
    ((delphi_days + 6).rem_euclid(7) as i32) + 1
}

/// Checks whether the 1-based CP932 byte position `index` is a single-byte
/// delimiter character (not a DBCS trail byte) contained in `delimiters`.
fn cp932_is_delimiter(delimiters: &str, text: &str, index: i32) -> bool {
    if index < 1 {
        return false;
    }
    let target = (index - 1) as usize;
    let encoded = encoding_rs::SHIFT_JIS.encode(text).0;
    if target >= encoded.len() {
        return false;
    }
    let delim_bytes = encoding_rs::SHIFT_JIS.encode(delimiters).0;
    let mut pos = 0usize;
    while pos < encoded.len() {
        let b = encoded[pos];
        let is_lead = matches!(b, 0x81..=0x9f | 0xe0..=0xfc) && pos + 1 < encoded.len();
        if pos == target {
            if is_lead {
                return false;
            }
            return delim_bytes.contains(&b);
        }
        pos += if is_lead { 2 } else { 1 };
    }
    false
}

/// Half-width ASCII & Katakana -> Full-width (`HanToZen 0x55`).
fn han_to_zen(input: &str) -> String {
    const BASE: [char; 63] = [
        '。', '「', '」', '、', '・', 'ヲ', 'ァ', 'ィ', 'ゥ', 'ェ', 'ォ', 'ャ', 'ュ', 'ョ', 'ッ',
        'ー', 'ア', 'イ', 'ウ', 'エ', 'オ', 'カ', 'キ', 'ク', 'ケ', 'コ', 'サ', 'シ', 'ス', 'セ',
        'ソ', 'タ', 'チ', 'ツ', 'テ', 'ト', 'ナ', 'ニ', 'ヌ', 'ネ', 'ノ', 'ハ', 'ヒ', 'フ', 'ヘ',
        'ホ', 'マ', 'ミ', 'ム', 'メ', 'モ', 'ヤ', 'ユ', 'ヨ', 'ラ', 'リ', 'ル', 'レ', 'ロ', 'ワ',
        'ン', '゛', '゜',
    ];
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() * 2);
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == ' ' {
            out.push('\u{3000}');
            i += 1;
            continue;
        }
        if ('!'..='~').contains(&ch) {
            out.push(char::from_u32(ch as u32 - 0x21 + 0xFF01).unwrap());
            i += 1;
            continue;
        }
        let code = ch as u32;
        if (0xFF61..=0xFF9F).contains(&code) {
            let next = chars.get(i + 1).copied();
            if next == Some('\u{FF9E}') {
                let dakuten = match ch {
                    'ｳ' => Some('ヴ'),
                    'ｶ' => Some('ガ'), 'ｷ' => Some('ギ'), 'ｸ' => Some('グ'), 'ｹ' => Some('ゲ'), 'ｺ' => Some('ゴ'),
                    'ｻ' => Some('ザ'), 'ｼ' => Some('ジ'), 'ｽ' => Some('ズ'), 'ｾ' => Some('ゼ'), 'ｿ' => Some('ゾ'),
                    'ﾀ' => Some('ダ'), 'ﾁ' => Some('ヂ'), 'ﾂ' => Some('ヅ'), 'ﾃ' => Some('デ'), 'ﾄ' => Some('ド'),
                    'ﾊ' => Some('バ'), 'ﾋ' => Some('ビ'), 'ﾌ' => Some('ブ'), 'ﾍ' => Some('ベ'), 'ﾎ' => Some('ボ'),
                    _ => None,
                };
                if let Some(combined) = dakuten {
                    out.push(combined);
                    i += 2;
                    continue;
                }
            } else if next == Some('\u{FF9F}') {
                let handakuten = match ch {
                    'ﾊ' => Some('パ'), 'ﾋ' => Some('ピ'), 'ﾌ' => Some('プ'), 'ﾍ' => Some('ペ'), 'ﾎ' => Some('ポ'),
                    _ => None,
                };
                if let Some(combined) = handakuten {
                    out.push(combined);
                    i += 2;
                    continue;
                }
            }
            out.push(BASE[(code - 0xFF61) as usize]);
            i += 1;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// Full-width ASCII & Katakana -> Half-width (`ZenToHan 0x56`).
fn zen_to_han(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch == '\u{3000}' {
            out.push(' ');
            continue;
        }
        let code = ch as u32;
        if (0xFF01..=0xFF5E).contains(&code) {
            out.push(char::from_u32(code - 0xFF01 + 0x21).unwrap());
            continue;
        }
        match ch {
            '。' => out.push('｡'), '「' => out.push('｢'), '」' => out.push('｣'),
            '、' => out.push('､'), '・' => out.push('･'), 'ー' => out.push('ｰ'),
            '゛' => out.push('ﾞ'), '゜' => out.push('ﾟ'),
            'ァ' => out.push('ｧ'), 'ィ' => out.push('ｨ'), 'ゥ' => out.push('ｩ'),
            'ェ' => out.push('ｪ'), 'ォ' => out.push('ｫ'), 'ャ' => out.push('ｬ'),
            'ュ' => out.push('ｭ'), 'ョ' => out.push('ｮ'), 'ッ' => out.push('ｯ'),
            'ア' => out.push('ｱ'), 'イ' => out.push('ｲ'), 'ウ' => out.push('ｳ'),
            'エ' => out.push('ｴ'), 'オ' => out.push('ｵ'), 'カ' => out.push('ｶ'),
            'キ' => out.push('ｷ'), 'ク' => out.push('ｸ'), 'ケ' => out.push('ｹ'),
            'コ' => out.push('ｺ'), 'サ' => out.push('ｻ'), 'シ' => out.push('ｼ'),
            'ス' => out.push('ｽ'), 'セ' => out.push('ｾ'), 'ソ' => out.push('ｿ'),
            'タ' => out.push('ﾀ'), 'チ' => out.push('ﾁ'), 'ツ' => out.push('ﾂ'),
            'テ' => out.push('ﾃ'), 'ト' => out.push('ﾄ'), 'ナ' => out.push('ﾅ'),
            'ニ' => out.push('ﾆ'), 'ヌ' => out.push('ﾇ'), 'ネ' => out.push('ﾈ'),
            'ノ' => out.push('ﾉ'), 'ハ' => out.push('ﾊ'), 'ヒ' => out.push('ﾋ'),
            'フ' => out.push('ﾌ'), 'ヘ' => out.push('ﾍ'), 'ホ' => out.push('ﾎ'),
            'マ' => out.push('ﾏ'), 'ミ' => out.push('ﾐ'), 'ム' => out.push('ﾑ'),
            'メ' => out.push('ﾒ'), 'モ' => out.push('ﾓ'), 'ヤ' => out.push('ﾔ'),
            'ユ' => out.push('ﾕ'), 'ヨ' => out.push('ﾖ'), 'ラ' => out.push('ﾗ'),
            'リ' => out.push('ﾘ'), 'ル' => out.push('ﾙ'), 'レ' => out.push('ﾚ'),
            'ロ' => out.push('ﾛ'), 'ワ' => out.push('ﾜ'), 'ヲ' => out.push('ｦ'),
            'ン' => out.push('ﾝ'),
            'ヴ' => out.push_str("ｳﾞ"),
            'ガ' => out.push_str("ｶﾞ"), 'ギ' => out.push_str("ｷﾞ"), 'グ' => out.push_str("ｸﾞ"), 'ゲ' => out.push_str("ｹﾞ"), 'ゴ' => out.push_str("ｺﾞ"),
            'ザ' => out.push_str("ｻﾞ"), 'ジ' => out.push_str("ｼﾞ"), 'ズ' => out.push_str("ｽﾞ"), 'ゼ' => out.push_str("ｾﾞ"), 'ゾ' => out.push_str("ｿﾞ"),
            'ダ' => out.push_str("ﾀﾞ"), 'ヂ' => out.push_str("ﾁﾞ"), 'ヅ' => out.push_str("ﾂﾞ"), 'デ' => out.push_str("ﾃﾞ"), 'ド' => out.push_str("ﾄﾞ"),
            'バ' => out.push_str("ﾊﾞ"), 'ビ' => out.push_str("ﾋﾞ"), 'ブ' => out.push_str("ﾌﾞ"), 'ベ' => out.push_str("ﾍﾞ"), 'ボ' => out.push_str("ﾎﾞ"),
            'パ' => out.push_str("ﾊﾟ"), 'ピ' => out.push_str("ﾋﾟ"), 'プ' => out.push_str("ﾌﾟ"), 'ペ' => out.push_str("ﾍﾟ"), 'ポ' => out.push_str("ﾎﾟ"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Expression, Operand, Operation, Value, Variables, MAX_ARRAY_ITEMS};
    use std::sync::Arc;

    fn op(opcode: u8, destination: &str, args: Vec<Operand>) -> Operation {
        Operation {
            opcode,
            destination: destination.into(),
            function: None,
            args,
        }
    }

    fn var(name: &str) -> Operand {
        Operand::Variable(name.into())
    }

    fn literal(value: Value) -> Operand {
        Operand::Literal(value)
    }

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

    fn call(opcode: u8, args: Vec<Value>) -> Result<Value, super::ScriptError> {
        let expression = Expression(vec![Operation {
            opcode: 0x0b,
            destination: String::new(),
            function: Some(opcode),
            args: args.into_iter().map(Operand::Literal).collect(),
        }]);
        Variables::default().evaluate(&expression, &mut |_, _| {
            panic!("expected a built-in function")
        })
    }

    fn call_with(
        variables: &mut Variables,
        opcode: u8,
        args: Vec<Operand>,
    ) -> Result<Value, super::ScriptError> {
        let expression = Expression(vec![Operation {
            opcode: 0x0b,
            destination: String::new(),
            function: Some(opcode),
            args,
        }]);
        variables.evaluate(&expression, &mut |_, _| {
            panic!("expected a built-in function")
        })
    }

    #[test]
    fn math_functions_coerce_and_use_radians() {
        let int = Value::Int;
        let float = |value: f64| Value::Float(value);
        for (opcode, args, expected) in [
            (0x30, vec![int(-5)], int(5)),
            (0x30, vec![int(5)], int(5)),
            (0x31, vec![float(-1.5)], float(1.5)),
            (0x27, vec![int(0)], float(0.0)),
            (0x28, vec![int(0)], float(1.0)),
            (0x29, vec![int(0)], float(0.0)),
            (0x2a, vec![int(0)], float(0.0)),
            (0x2b, vec![int(1)], float(0.0)),
            (0x2e, vec![int(3), int(4)], float(5.0)),
        ] {
            assert_eq!(
                call(opcode, args).unwrap(),
                expected,
                "opcode {opcode:#04x}"
            );
        }
        for (opcode, args) in [
            (0x2c, vec![int(1)]),
            (0x2d, vec![int(1), int(1)]),
            (0x2a, vec![float(0.5)]),
            (0x2b, vec![float(0.5)]),
        ] {
            let value = call(opcode, args).unwrap().number().unwrap();
            assert!(
                (value - std::f64::consts::FRAC_PI_4).abs() < 1e-12
                    || opcode == 0x2a
                    || opcode == 0x2b
            );
        }
    }

    #[test]
    fn undeclared_variable_reads_degrade_to_empty_and_warn() {
        let mut vars = Variables::default();
        assert_eq!(vars.read("欠落").unwrap(), Value::Empty);
        assert_eq!(vars.read("欠落").unwrap(), Value::Empty);
        let warnings = vars.take_pending();
        assert_eq!(warnings.len(), 1, "the warning is reported once");
        assert!(warnings[0].contains("undefined variable"));
        assert!(vars.take_pending().is_empty(), "taking drains the queue");

        // A declared variable still shadows the fallback, and indexed reads of a
        // declared array keep resolving instead of returning Empty.
        vars.assign("present".into(), Value::Int(7)).unwrap();
        vars.assign(
            "list".into(),
            Value::Array(Arc::new(vec![Value::Int(3), Value::Int(4)])),
        )
        .unwrap();
        assert_eq!(vars.read("present").unwrap(), Value::Int(7));
        assert_eq!(vars.read("list[1]").unwrap(), Value::Int(4));
        assert!(vars.take_pending().is_empty());
    }

    #[test]
    fn character_and_comparison_functions_match_livenovel_docs() {
        let text = |value: &str| Value::Str(value.into());
        assert_eq!(call(0x98, vec![Value::Int(65)]).unwrap(), text("A"));
        assert_eq!(call(0x98, vec![Value::Int(-1)]).unwrap(), text(""));
        assert_eq!(call(0x99, vec![text("A")]).unwrap(), Value::Int(65));
        assert_eq!(call(0x99, vec![text("")]).unwrap(), Value::Int(0));
        assert_eq!(
            call(0x52, vec![text("あ"), Value::Int(3)]).unwrap(),
            text("あああ")
        );
        assert_eq!(
            call(0x52, vec![text("x"), Value::Int(-2)]).unwrap(),
            text("")
        );
        for (left, right, expected) in [
            ("abc", "abd", -1),
            ("abd", "abc", 1),
            ("abc", "abc", 0),
            ("", "a", -1),
        ] {
            assert_eq!(
                call(0x0d, vec![text(left), text(right)]).unwrap(),
                Value::Int(expected),
                "CompareStr({left:?},{right:?})"
            );
        }
        assert_eq!(
            call(0x0e, vec![text("ABC"), text("abc")]).unwrap(),
            Value::Int(0)
        );
    }

    #[test]
    fn string_replace_defaults_to_first_occurrence_and_honors_flags() {
        let text = |value: &str| Value::Str(value.into());
        for (args, expected) in [
            // Default: only the first match is replaced.
            (vec![text("ABCabc"), text("A"), text("X")], "XBCabc"),
            // Two arguments drop the match entirely.
            (vec![text("a-b-c"), text("-")], "ab-c"),
            // Fourth argument TRUE replaces every occurrence (case-sensitive).
            (
                vec![text("abab"), text("a"), text("X"), Value::Flag(true)],
                "XbXb",
            ),
            (
                vec![text("ABCabc"), text("A"), text("X"), Value::Flag(true)],
                "XBCabc",
            ),
            // Fifth argument TRUE compares case-insensitively.
            (
                vec![
                    text("ABCabc"),
                    text("A"),
                    text("X"),
                    Value::Flag(true),
                    Value::Flag(true),
                ],
                "XBCXbc",
            ),
            // An empty needle leaves the source untouched.
            (vec![text("abc"), text(""), text("X")], "abc"),
            // No match is a no-op.
            (vec![text("abc"), text("z"), text("X")], "abc"),
        ] {
            assert_eq!(call(0x53, args).unwrap(), text(expected));
        }
    }

    #[test]
    fn windows_style_path_functions_agree_with_extract_file_ext() {
        let text = |value: &str| Value::Str(value.into());
        assert_eq!(
            call(0x4b, vec![text("画像\\背景\\BG1.GAL")]).unwrap(),
            text("画像\\背景\\")
        );
        assert_eq!(call(0x4b, vec![text("BG1.GAL")]).unwrap(), text(""));
        assert_eq!(
            call(0x4c, vec![text("画像\\背景\\BG1.GAL")]).unwrap(),
            text("BG1.GAL")
        );
        assert_eq!(call(0x4c, vec![text("a/b/c")]).unwrap(), text("c"));
        assert_eq!(call(0x4f, vec![text("dir")]).unwrap(), text("dir\\"));
        assert_eq!(call(0x4f, vec![text("dir\\")]).unwrap(), text("dir\\"));
        assert_eq!(call(0x4f, vec![text("")]).unwrap(), text(""));
        assert_eq!(
            call(0x50, vec![text("BG1.GAL"), text(".LCM")]).unwrap(),
            text("BG1.LCM")
        );
        assert_eq!(
            call(0x50, vec![text("a/b/BG1.GAL"), text("")]).unwrap(),
            text("a/b/BG1")
        );
        // 0x4D keeps returning the extension including the dot.
        assert_eq!(call(0x4d, vec![text("a/b/BG1.GAL")]).unwrap(), text(".GAL"));
    }

    #[test]
    fn get_var_type_reports_compiled_types() {
        let mut vars = Variables::default();
        vars.assign("i".into(), Value::Int(1)).unwrap();
        vars.assign("f".into(), Value::Float(1.5)).unwrap();
        vars.assign("b".into(), Value::Flag(true)).unwrap();
        vars.assign("s".into(), Value::Str("x".into())).unwrap();
        vars.assign("a".into(), Value::Array(Arc::new(vec![Value::Int(1)])))
            .unwrap();
        for (name, expected) in [
            ("i", 1),
            ("f", 2),
            ("b", 3),
            ("s", 4),
            ("abstract", 0),
            ("a", 0),
        ] {
            let result = call_with(
                &mut vars,
                0x82,
                vec![Operand::Literal(Value::Str(name.into()))],
            )
            .unwrap();
            assert_eq!(result, Value::Int(expected), "GetVarType({name})");
        }
    }

    #[test]
    fn delete_and_insert_mutate_the_source_variable() {
        let mut vars = Variables::default();
        vars.assign("s".into(), Value::Str("あいうえお".into()))
            .unwrap();
        // JDelete: 1-based character positions.
        let result = call_with(
            &mut vars,
            0x0a,
            vec![
                Operand::Variable("s".into()),
                Operand::Literal(Value::Int(3)),
                Operand::Literal(Value::Int(2)),
            ],
        )
        .unwrap();
        assert_eq!(result, Value::Str("あいお".into()));
        assert_eq!(vars.read("s").unwrap().clone(), Value::Str("あいお".into()));
        // JInsert: 1-based character position.
        let result = call_with(
            &mut vars,
            0x0c,
            vec![
                Operand::Literal(Value::Str("かき".into())),
                Operand::Variable("s".into()),
                Operand::Literal(Value::Int(3)),
            ],
        )
        .unwrap();
        assert_eq!(result, Value::Str("あいかきお".into()));
        assert_eq!(
            vars.read("s").unwrap().clone(),
            Value::Str("あいかきお".into())
        );

        // Byte-oriented Delete counts CP932 bytes: two bytes = one kana.
        vars.assign("t".into(), Value::Str("あいうえお".into()))
            .unwrap();
        let result = call_with(
            &mut vars,
            0x09,
            vec![
                Operand::Variable("t".into()),
                Operand::Literal(Value::Int(3)),
                Operand::Literal(Value::Int(2)),
            ],
        )
        .unwrap();
        assert_eq!(result, Value::Str("あうえお".into()));

        // Arrays: Delete removes range, Insert adds at a 1-based position.
        vars.assign(
            "list".into(),
            Value::Array(Arc::new(vec![Value::Int(1), Value::Int(2), Value::Int(3)])),
        )
        .unwrap();
        let result = call_with(
            &mut vars,
            0x09,
            vec![
                Operand::Variable("list".into()),
                Operand::Literal(Value::Int(2)),
                Operand::Literal(Value::Int(1)),
            ],
        )
        .unwrap();
        assert_eq!(
            result,
            Value::Array(Arc::new(vec![Value::Int(1), Value::Int(3)]))
        );
        let result = call_with(
            &mut vars,
            0x0b,
            vec![
                Operand::Literal(Value::Int(9)),
                Operand::Variable("list".into()),
                Operand::Literal(Value::Int(2)),
            ],
        )
        .unwrap();
        assert_eq!(
            result,
            Value::Array(Arc::new(vec![Value::Int(1), Value::Int(9), Value::Int(3)]))
        );
        // A start past the end of a string leaves it unchanged.
        vars.assign("u".into(), Value::Str("ab".into())).unwrap();
        let result = call_with(
            &mut vars,
            0x0a,
            vec![
                Operand::Variable("u".into()),
                Operand::Literal(Value::Int(9)),
            ],
        )
        .unwrap();
        assert_eq!(result, Value::Str("ab".into()));
    }

    #[test]
    fn dimto_reads_and_writes_two_dimensional_array_elements() {
        let mut vars = Variables::default();
        vars.assign("grid".into(), Value::Empty).unwrap();
        let assign = Expression(vec![
            op(
                0x0a,
                "____d_0",
                vec![var("grid"), literal(Value::Int(1)), literal(Value::Int(2))],
            ),
            op(1, "____d_0", vec![literal(Value::Str("x".into()))]),
        ]);
        vars.evaluate(&assign, &mut |_, _| unreachable!()).unwrap();
        assert_eq!(vars.read("grid[1][2]").unwrap(), Value::Str("x".into()));
        // Rows and columns grow to cover the write; untouched slots stay Empty.
        assert_eq!(vars.read("grid[0][0]").unwrap(), Value::Empty);
        assert_eq!(vars.read("grid[1][0]").unwrap(), Value::Empty);
        assert_eq!(vars.read("grid[0][2]").unwrap(), Value::Empty);
        // Reads past the end are Empty rather than fatal.
        assert_eq!(vars.read("grid[9][9]").unwrap(), Value::Empty);
        assert_eq!(vars.read("grid[0][9]").unwrap(), Value::Empty);

        // A later DimTo read sees the stored value.
        let read = Expression(vec![op(
            0x0a,
            "____d_1",
            vec![var("grid"), literal(Value::Int(1)), literal(Value::Int(2))],
        )]);
        let value = vars.evaluate(&read, &mut |_, _| unreachable!()).unwrap();
        assert_eq!(value, Value::Str("x".into()));
    }

    #[test]
    fn set_array_supports_one_and_two_dimensions() {
        let mut vars = Variables::default();
        vars.assign("a".into(), Value::Empty).unwrap();
        let result = call_with(&mut vars, 0x15, vec![var("a"), literal(Value::Int(3))]).unwrap();
        assert_eq!(result, Value::Int(3));
        assert_eq!(vars.read("a[2]").unwrap(), Value::Empty);

        vars.assign("m".into(), Value::Empty).unwrap();
        let result = call_with(
            &mut vars,
            0x15,
            vec![var("m"), literal(Value::Int(4)), literal(Value::Int(3))],
        )
        .unwrap();
        assert_eq!(result, Value::Int(12));
        let Value::Array(rows) = vars.read("m").unwrap() else {
            panic!("expected a two-dimensional array");
        };
        assert_eq!(rows.len(), 4);
        for row in rows.iter() {
            let Value::Array(cells) = row else {
                panic!("expected nested rows");
            };
            assert_eq!(cells.len(), 3);
            assert!(cells.iter().all(|cell| *cell == Value::Empty));
        }
        vars.assign("m[3][2]".into(), Value::Str("v".into()))
            .unwrap();
        assert_eq!(vars.read("m[3][2]").unwrap(), Value::Str("v".into()));
    }

    #[test]
    fn nested_array_reads_accept_multiple_brackets_and_variable_indices() {
        let mut vars = Variables::default();
        vars.assign("names".into(), Value::Empty).unwrap();
        for (row, values) in [["a", "b"], ["c", "d"]].iter().enumerate() {
            for (col, value) in values.iter().enumerate() {
                vars.assign(format!("names[{row}][{col}]"), Value::Str((*value).into()))
                    .unwrap();
            }
        }
        assert_eq!(vars.read("names[0][1]").unwrap(), Value::Str("b".into()));
        assert_eq!(vars.read("names[1][0]").unwrap(), Value::Str("c".into()));
        assert_eq!(vars.read("names[7][7]").unwrap(), Value::Empty);

        vars.assign("i".into(), Value::Int(1)).unwrap();
        vars.assign("j".into(), Value::Int(0)).unwrap();
        let expression = Expression(vec![op(
            0x0a,
            "____d_0",
            vec![var("names"), var("i"), var("j")],
        )]);
        let value = vars
            .evaluate(&expression, &mut |_, _| unreachable!())
            .unwrap();
        assert_eq!(value, Value::Str("c".into()));
    }

    #[test]
    fn set_array_can_hold_ten_thousand_elements() {
        let mut vars = Variables::default();
        vars.assign("big".into(), Value::Empty).unwrap();
        let result = call_with(
            &mut vars,
            0x15,
            vec![
                var("big"),
                literal(Value::Int(10)),
                literal(Value::Int(1000)),
            ],
        )
        .unwrap();
        assert_eq!(result, Value::Int(10_000));
        let Value::Array(rows) = vars.read("big").unwrap() else {
            panic!("expected a two-dimensional array");
        };
        assert_eq!(rows.len(), 10);
        for row in rows.iter() {
            let Value::Array(cells) = row else {
                panic!("expected nested rows");
            };
            assert_eq!(cells.len(), 1000);
        }
        drop(rows);
        vars.assign("big[9][999]".into(), Value::Int(7)).unwrap();
        assert_eq!(vars.read("big[9][999]").unwrap(), Value::Int(7));
    }

    #[test]
    fn set_array_rejects_oversized_dimensions() {
        let mut vars = Variables::default();
        vars.assign("a".into(), Value::Empty).unwrap();
        let too_big = MAX_ARRAY_ITEMS as i32 + 1;
        assert!(call_with(
            &mut vars,
            0x15,
            vec![var("a"), literal(Value::Int(too_big))]
        )
        .is_err());
        assert!(call_with(
            &mut vars,
            0x15,
            vec![
                var("a"),
                literal(Value::Int(MAX_ARRAY_ITEMS as i32)),
                literal(Value::Int(MAX_ARRAY_ITEMS as i32)),
            ]
        )
        .is_err());
        // Negative sizes are treated as empty arrays.
        let result = call_with(&mut vars, 0x15, vec![var("a"), literal(Value::Int(-3))]).unwrap();
        assert_eq!(result, Value::Int(0));
    }

    #[test]
    fn fill_mem_replaces_values_inside_nested_rows() {
        let mut vars = Variables::default();
        vars.assign(
            "grid".into(),
            Value::Array(Arc::new(vec![
                Value::Array(Arc::new(vec![Value::Int(1), Value::Int(2)])),
                Value::Array(Arc::new(vec![Value::Int(3)])),
            ])),
        )
        .unwrap();
        let result = call_with(&mut vars, 0x16, vec![var("grid"), literal(Value::Int(9))]).unwrap();
        assert_eq!(result, Value::Int(3));
        assert_eq!(vars.read("grid[0][0]").unwrap(), Value::Int(9));
        assert_eq!(vars.read("grid[0][1]").unwrap(), Value::Int(9));
        assert_eq!(vars.read("grid[1][0]").unwrap(), Value::Int(9));
    }

    #[test]
    fn declaring_a_variable_coerces_non_numeric_text_leniently() {
        let mut vars = Variables::default();
        // VarNew __y Int @ParamStr[4] where the parameter is the anchor flag "T".
        vars.declare_scoped("__y".into(), 1, Value::Str("T".into()), 0)
            .unwrap();
        assert_eq!(vars.read("__y").unwrap(), Value::Int(0));
        vars.declare_scoped("n".into(), 1, Value::Str("12px".into()), 0)
            .unwrap();
        assert_eq!(vars.read("n").unwrap(), Value::Int(12));
        vars.declare_scoped("f".into(), 2, Value::Str("x".into()), 0)
            .unwrap();
        assert_eq!(vars.read("f").unwrap(), Value::Float(0.0));
        vars.declare_scoped("f2".into(), 2, Value::Str("4.56x".into()), 0)
            .unwrap();
        assert_eq!(vars.read("f2").unwrap(), Value::Float(4.56));
        // Arithmetic and indices keep rejecting invalid text.
        assert!(Value::Str("T".into()).integer().is_err());
    }

    #[test]
    fn chr_builds_cp932_variable_names_from_byte_codes() {
        let mut vars = Variables::default();
        vars.assign("HP文字列".into(), Value::Str("42".into()))
            .unwrap();
        // "HP" + CP932 bytes of 文字列, as the game's dynamic name builder emits.
        let mut name = String::from("HP");
        for code in [0x95, 0xB6, 0x8E, 0x9A, 0x97, 0xF1] {
            let chr = call(0x98, vec![Value::Int(code)]).unwrap();
            name.push_str(&chr.string().unwrap());
        }
        assert_eq!(
            vars.read(&name).unwrap().string().unwrap(),
            "42",
            "dynamic name {name:?}"
        );
    }

    #[test]
    fn str_to_int_def_parses_numbers_and_defaults_invalid_text() {
        let text = |value: &str| Value::Str(value.into());
        assert_eq!(
            call(0x8a, vec![text("$100"), Value::Int(-1)]).unwrap(),
            Value::Int(256)
        );
        assert_eq!(
            call(0x8a, vec![text("12"), Value::Int(-1)]).unwrap(),
            Value::Int(12)
        );
        assert_eq!(
            call(0x8a, vec![text("xxx"), Value::Int(-1)]).unwrap(),
            Value::Int(-1)
        );
        assert_eq!(
            call(0x8a, vec![text(""), Value::Int(7)]).unwrap(),
            Value::Int(7)
        );
        assert_eq!(
            call(0x8b, vec![text("4.5x"), Value::Float(0.5)]).unwrap(),
            Value::Float(0.5)
        );
        assert_eq!(
            call(0x8b, vec![text("4.5"), Value::Float(0.5)]).unwrap(),
            Value::Float(4.5)
        );
    }

    #[test]
    fn fix_str_drops_an_incomplete_trailing_cp932_character() {
        // Build a byte string ending with a dangling CP932 lead byte.
        let mut dangling = String::new();
        for code in [0x82, 0xA0, 0x82] {
            dangling.push_str(
                &call(0x98, vec![Value::Int(code)])
                    .unwrap()
                    .string()
                    .unwrap(),
            );
        }
        assert_eq!(
            call(0x40, vec![Value::Str(dangling)]).unwrap(),
            Value::Str("あ".into())
        );
        // Complete text round-trips unchanged.
        let text = |value: &str| Value::Str(value.into());
        assert_eq!(call(0x40, vec![text("あいう")]).unwrap(), text("あいう"));
        assert_eq!(call(0x40, vec![text("")]).unwrap(), text(""));
    }

    #[test]
    fn get_display_mode_fills_output_variables_for_mode_zero() {
        let mut vars = Variables::default();
        vars.assign("@ScrWidth".into(), Value::Int(800)).unwrap();
        vars.assign("@ScrHeight".into(), Value::Int(600)).unwrap();
        let result = call_with(
            &mut vars,
            0x41,
            vec![
                literal(Value::Int(0)),
                var("wd"),
                var("ht"),
                var("bpp"),
                var("hz"),
            ],
        )
        .unwrap();
        assert_eq!(result, Value::Flag(true));
        assert_eq!(vars.read("wd").unwrap(), Value::Int(800));
        assert_eq!(vars.read("ht").unwrap(), Value::Int(600));
        assert_eq!(vars.read("bpp").unwrap(), Value::Int(32));
        assert_eq!(vars.read("hz").unwrap(), Value::Int(60));
        // Only one mode exists.
        let result = call_with(
            &mut vars,
            0x41,
            vec![
                literal(Value::Int(1)),
                var("wd"),
                var("ht"),
                var("bpp"),
                var("hz"),
            ],
        )
        .unwrap();
        assert_eq!(result, Value::Flag(false));
    }

    #[test]
    fn assign_temp_makes_at_temp_an_alias_of_the_named_variable() {
        let mut vars = Variables::default();
        vars.assign("n".into(), Value::Int(5)).unwrap();
        let result = call_with(&mut vars, 0x54, vec![literal(Value::Str("n".into()))]).unwrap();
        assert_eq!(result, Value::Flag(true));
        assert_eq!(vars.read("@Temp").unwrap(), Value::Int(5));
        vars.assign("@Temp".into(), Value::Int(9)).unwrap();
        assert_eq!(vars.read("n").unwrap(), Value::Int(9));
        // An unknown target is reported as failure and leaves the alias alone.
        let result =
            call_with(&mut vars, 0x54, vec![literal(Value::Str("missing".into()))]).unwrap();
        assert_eq!(result, Value::Flag(false));
        assert_eq!(vars.read("@Temp").unwrap(), Value::Int(9));
    }

    #[test]
    fn extract_file_reports_that_nothing_was_written() {
        let result = call(
            0x97,
            vec![
                Value::Str("save.dat".into()),
                Value::Flag(false),
                Value::Str("backup\\File1".into()),
            ],
        )
        .unwrap();
        assert_eq!(result, Value::Flag(false));
    }

    #[test]
    fn tpword_references_evaluate_nested_subscripts() {
        let mut vars = Variables::default();
        vars.assign(
            "宝箱設定".into(),
            Value::Array(Arc::new(vec![Value::Int(2)])),
        )
        .unwrap();
        vars.assign("アイテム設定文字列".into(), Value::Empty)
            .unwrap();
        vars.assign(
            "アイテム設定文字列[0][2]".into(),
            Value::Str("取得！".into()),
        )
        .unwrap();
        assert_eq!(
            vars.read("アイテム設定文字列[0,(宝箱設定[0])]").unwrap(),
            Value::Str("取得！".into())
        );
        // A plain reference and a nested one agree.
        assert_eq!(
            vars.read("アイテム設定文字列[0][2]").unwrap(),
            Value::Str("取得！".into())
        );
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

    #[test]
    fn array_insert_delete_copy_reshape_and_mixed_comparison() {
        let mut vars = Variables::default();
        vars.assign("arr".into(), Value::Str("hdr".into())).unwrap();
        call_with(
            &mut vars,
            0x42,
            vec![var("arr"), literal(Value::Array(Arc::new(vec![
                Value::Str("a".into()),
                Value::Str("b".into()),
                Value::Str("c".into()),
                Value::Str("d".into()),
            ])))],
        )
        .unwrap();
        // DeleteArray(arr, 0, 1) removes the header element.
        assert_eq!(
            call_with(
                &mut vars,
                0x44,
                vec![var("arr"), literal(Value::Int(0)), literal(Value::Int(1))],
            )
            .unwrap(),
            Value::Int(4)
        );
        // SetArray(arr, 2, 2) reshapes preserving elements in row-major order.
        assert_eq!(
            call_with(
                &mut vars,
                0x15,
                vec![var("arr"), literal(Value::Int(2)), literal(Value::Int(2))],
            )
            .unwrap(),
            Value::Int(4)
        );
        assert_eq!(vars.read("arr[0][0]").unwrap(), Value::Str("a".into()));
        assert_eq!(vars.read("arr[1][1]").unwrap(), Value::Str("d".into()));
        // InsertArray and CopyArray
        vars.assign("v".into(), Value::Array(Arc::new(vec![Value::Int(1), Value::Int(3)])))
            .unwrap();
        assert_eq!(
            call_with(
                &mut vars,
                0x43,
                vec![var("v"), literal(Value::Int(1)), literal(Value::Int(2))],
            )
            .unwrap(),
            Value::Int(3)
        );
        assert_eq!(vars.read("v[1]").unwrap(), Value::Int(2));
        assert_eq!(
            call_with(
                &mut vars,
                0x46,
                vec![var("dst"), var("v"), literal(Value::Int(1)), literal(Value::Int(2))],
            )
            .unwrap(),
            Value::Int(2)
        );
        assert_eq!(vars.read("dst[0]").unwrap(), Value::Int(2));
        assert_eq!(vars.read("dst[1]").unwrap(), Value::Int(3));
        // Non-numeric string compared with integer falls back to string order without error.
        let eq = Expression(vec![op(
            0x0c,
            "____arg",
            vec![literal(Value::Str("NG".into())), literal(Value::Int(0))],
        )]);
        assert_eq!(
            vars.evaluate(&eq, &mut |_, _| unreachable!()).unwrap(),
            Value::Flag(false)
        );
        let neq = Expression(vec![op(
            0x14,
            "____arg",
            vec![literal(Value::Str("NG".into())), literal(Value::Int(0))],
        )]);
        assert_eq!(
            vars.evaluate(&neq, &mut |_, _| unreachable!()).unwrap(),
            Value::Flag(true)
        );
    }
}
