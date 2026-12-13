use std::{collections::HashMap, mem::size_of};

use serde::{Deserialize, Serialize};

use super::{
    expression::{Value, ValueSnapshot},
    fail, key, ScriptError,
};

const MAX_TABLES: usize = 256;
const MAX_TABLE_NAME_BYTES: usize = 1024;
const MAX_TSV_BYTES: usize = 2 * 1024 * 1024;
const MAX_DATABASE_BYTES: usize = 16 * 1024 * 1024;
const MAX_FIELDS: usize = 128;
const MAX_ROWS: usize = 65_536;

#[derive(Default)]
pub(super) struct Database {
    tables: Vec<Table>,
    active: Option<usize>,
    data_bytes: usize,
}

struct Table {
    name: String,
    status: bool,
    data: TableData,
}

#[derive(Default)]
struct TableData {
    fields: Vec<Field>,
    rows: Vec<Vec<Value>>,
}

struct Field {
    name: String,
    kind: FieldKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum FieldKind {
    Int,
    Float,
    Flag,
    Text(usize),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct DatabaseSnapshot {
    #[serde(default)]
    tables: Vec<TableSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct TableSnapshot {
    name: String,
    status: bool,
    #[serde(default)]
    fields: Vec<FieldSnapshot>,
    #[serde(default)]
    rows: Vec<Vec<ValueSnapshot>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FieldSnapshot {
    name: String,
    kind: FieldKind,
}

impl Database {
    pub fn evaluate(
        &mut self,
        opcode: u8,
        args: &[Value],
        resources: &HashMap<String, String>,
    ) -> Result<Option<Value>, ScriptError> {
        let result = match (opcode, args) {
            (0x57, [name, status]) => Value::Flag(self.create(name.string()?, status.truth()?)),
            (0x6b, [path]) => {
                let source = key(&path.string()?)
                    .ok()
                    .and_then(|path| resources.get(&path));
                Value::Flag(source.is_some_and(|source| self.load_tsv(source)))
            }
            (0x75, []) => Value::Flag(self.delete(self.active)),
            (0x75, [name]) => {
                let name = name.string()?;
                let index = self.tables.iter().position(|table| table.name == name);
                Value::Flag(self.delete(index))
            }
            (0x9f, []) => Value::Int(self.tables.len() as i32),
            (0xa0, [index]) => {
                let index = index.integer()?;
                match self.tables.get(index as usize) {
                    Some(table) => Value::Array(
                        vec![Value::Str(table.name.clone()), Value::Flag(table.status)].into(),
                    ),
                    None => Value::Empty,
                }
            }
            // DBDirectGet*/DBDirectSet*: find every row whose listed fields equal
            // the listed values and read or replace one field of those rows.
            (0x6c..=0x73, args) => match self.direct(opcode, args)? {
                Some(value) => value,
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        Ok(Some(result))
    }

    /// LiveNovel database direct access. The documented signature is
    /// `(table, fields, values, caseInsensitive, partialMatch, resultField, default)`
    /// for the getters and the last argument is the value to store for the setters.
    /// `fields`/`values` accept one scalar or an array of conditions; a table or
    /// field that does not exist yields the default (getter) or FALSE (setter).
    fn direct(&mut self, opcode: u8, args: &[Value]) -> Result<Option<Value>, ScriptError> {
        let (kind, write) = match opcode {
            0x6c => (DirectKind::Int, false),
            0x6d => (DirectKind::Int, true),
            0x6e => (DirectKind::Float, false),
            0x6f => (DirectKind::Float, true),
            0x70 => (DirectKind::Flag, false),
            0x71 => (DirectKind::Flag, true),
            0x72 => (DirectKind::Text, false),
            0x73 => (DirectKind::Text, true),
            _ => return Ok(None),
        };
        let [table_name, fields, values, insensitive, partial, result, argument] = args else {
            return Ok(None);
        };
        let table_name = table_name.string()?;
        let fields = string_list(fields)?;
        let values = value_list(values);
        let insensitive = insensitive.truth()?;
        let partial = partial.truth()?;
        let result = result.string()?;
        let missing = || {
            if write {
                Value::Flag(false)
            } else {
                argument.clone()
            }
        };
        let Some(index) = self.tables.iter().position(|table| table.name == table_name) else {
            return Ok(Some(missing()));
        };
        if fields.is_empty() || fields.len() != values.len() {
            return Ok(Some(missing()));
        }
        let table = &mut self.tables[index];
        let Some(column) = table.data.field_index(&result) else {
            return Ok(Some(missing()));
        };
        if !write {
            let Some(row) = table.data.rows.iter().find(|row| {
                row_matches(&table.data, row, &fields, &values, insensitive, partial)
            }) else {
                return Ok(Some(argument.clone()));
            };
            return Ok(Some(kind.read(&row[column])));
        }
        let coerced = table.data.fields[column].coerce(argument.clone())?;
        let matched: Vec<usize> = table
            .data
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row_matches(&table.data, row, &fields, &values, insensitive, partial)
            })
            .map(|(row, _)| row)
            .collect();
        let before = table.data.memory_size();
        for row in &matched {
            table.data.rows[*row][column] = coerced.clone();
        }
        let after = table.data.memory_size();
        self.data_bytes = self.data_bytes + after - before;
        Ok(Some(Value::Flag(!matched.is_empty())))
    }

    fn create(&mut self, name: String, status: bool) -> bool {
        if name.is_empty()
            || name.len() > MAX_TABLE_NAME_BYTES
            || self.tables.len() >= MAX_TABLES
            || self.tables.iter().any(|table| table.name == name)
        {
            return false;
        }
        self.active = Some(self.tables.len());
        self.tables.push(Table {
            name,
            status,
            data: TableData::default(),
        });
        true
    }

    fn delete(&mut self, index: Option<usize>) -> bool {
        let Some(index) = index else {
            return false;
        };
        self.data_bytes -= self.tables.remove(index).data.memory_size();
        self.active = match self.active {
            Some(active) if active == index => None,
            Some(active) if active > index => Some(active - 1),
            active => active,
        };
        true
    }

    fn load_tsv(&mut self, source: &str) -> bool {
        let Some(active) = self.active else {
            return false;
        };
        let table = &mut self.tables[active];
        let other_data = self.data_bytes - table.data.memory_size();
        let Some(data) = TableData::parse(source, MAX_DATABASE_BYTES - other_data) else {
            return false;
        };
        self.data_bytes = other_data + data.memory_size();
        table.data = data;
        true
    }

    pub fn snapshot(&self) -> DatabaseSnapshot {
        let tables = self
            .tables
            .iter()
            .map(|table| TableSnapshot {
                name: table.name.clone(),
                status: table.status,
                fields: table
                    .data
                    .fields
                    .iter()
                    .map(|field| FieldSnapshot {
                        name: field.name.clone(),
                        kind: field.kind.clone(),
                    })
                    .collect(),
                rows: table
                    .data
                    .rows
                    .iter()
                    .map(|row| row.iter().map(ValueSnapshot::from_value).collect())
                    .collect(),
            })
            .collect();
        DatabaseSnapshot {
            tables,
            active: self.active,
        }
    }

    pub fn restore(snapshot: DatabaseSnapshot) -> Result<Self, ScriptError> {
        if snapshot.tables.len() > MAX_TABLES {
            return Err(fail("snapshot database exceeds table limit"));
        }
        if snapshot
            .active
            .is_some_and(|index| index >= snapshot.tables.len())
        {
            return Err(fail("snapshot database active table out of range"));
        }
        let mut tables = Vec::with_capacity(snapshot.tables.len());
        let mut data_bytes = 0usize;
        for table_snap in snapshot.tables {
            if table_snap.name.is_empty() || table_snap.name.len() > MAX_TABLE_NAME_BYTES {
                return Err(fail("invalid snapshot database table name"));
            }
            if table_snap.fields.len() > MAX_FIELDS || table_snap.rows.len() > MAX_ROWS {
                return Err(fail("snapshot database table exceeds dimensions"));
            }
            let fields: Vec<Field> = table_snap
                .fields
                .into_iter()
                .map(|field| Field {
                    name: field.name,
                    kind: field.kind,
                })
                .collect();
            let mut rows = Vec::with_capacity(table_snap.rows.len());
            for row_snap in table_snap.rows {
                if row_snap.len() != fields.len() {
                    return Err(fail("snapshot database row column count mismatch"));
                }
                let mut row = Vec::with_capacity(row_snap.len());
                for cell in row_snap {
                    row.push(cell.into_value()?);
                }
                rows.push(row);
            }
            let data = TableData { fields, rows };
            let mem = data.memory_size();
            data_bytes = data_bytes
                .checked_add(mem)
                .filter(|&total| total <= MAX_DATABASE_BYTES)
                .ok_or_else(|| fail("snapshot database exceeds memory budget"))?;
            tables.push(Table {
                name: table_snap.name,
                status: table_snap.status,
                data,
            });
        }
        Ok(Self {
            tables,
            active: snapshot.active,
            data_bytes,
        })
    }
}

impl TableData {
    fn field_index(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|field| field.name == name)
    }

    fn parse(source: &str, budget: usize) -> Option<Self> {
        if source.len() > MAX_TSV_BYTES {
            return None;
        }
        let mut lines = source.lines();
        let mut fields = Vec::new();
        let mut bytes = 0;
        for column in lines.next()?.split('\t') {
            if fields.len() == MAX_FIELDS {
                return None;
            }
            let field = Field::parse(column)?;
            if fields
                .iter()
                .any(|previous: &Field| previous.name == field.name)
            {
                return None;
            }
            bytes += size_of::<Field>() + field.name.len();
            fields.push(field);
        }
        if bytes > budget {
            return None;
        }
        let mut rows = Vec::new();
        for line in lines {
            if rows.len() == MAX_ROWS {
                return None;
            }
            let mut columns = line.split('\t');
            let mut row = Vec::with_capacity(fields.len());
            for field in &fields {
                row.push(field.value(columns.next()?)?);
            }
            if columns.next().is_some() {
                return None;
            }
            bytes += row_size(&row);
            if bytes > budget {
                return None;
            }
            rows.push(row);
        }
        Some(Self { fields, rows })
    }

    fn memory_size(&self) -> usize {
        self.fields
            .iter()
            .map(|field| size_of::<Field>() + field.name.len())
            .sum::<usize>()
            + self.rows.iter().map(|row| row_size(row)).sum::<usize>()
    }
}

fn row_size(row: &[Value]) -> usize {
    size_of::<Vec<Value>>()
        + std::mem::size_of_val(row)
        + row
            .iter()
            .map(|value| match value {
                Value::Str(text) => text.len(),
                _ => 0,
            })
            .sum::<usize>()
}

#[derive(Clone, Copy)]
enum DirectKind {
    Int,
    Float,
    Flag,
    Text,
}

impl DirectKind {
    /// Read a matched cell as the function's result type.
    fn read(self, cell: &Value) -> Value {
        match self {
            Self::Int => Value::Int(cell.integer().unwrap_or(0)),
            Self::Float => Value::Float(cell.number().unwrap_or(0.0)),
            Self::Flag => Value::Flag(cell.truth().unwrap_or(false)),
            Self::Text => Value::Str(cell.string().unwrap_or_default()),
        }
    }
}

/// Condition operands may be one scalar or an array of conditions.
fn string_list(value: &Value) -> Result<Vec<String>, ScriptError> {
    match value {
        Value::Array(items) => items.iter().map(Value::string).collect(),
        value => Ok(vec![value.string()?]),
    }
}

fn value_list(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.as_ref().clone(),
        value => vec![value.clone()],
    }
}

fn row_matches(
    data: &TableData,
    row: &[Value],
    fields: &[String],
    values: &[Value],
    insensitive: bool,
    partial: bool,
) -> bool {
    fields.iter().zip(values).all(|(field, expected)| {
        data.field_index(field)
            .is_some_and(|column| cell_matches(&row[column], expected, insensitive, partial))
    })
}

fn cell_matches(cell: &Value, expected: &Value, insensitive: bool, partial: bool) -> bool {
    match cell {
        Value::Int(number) => expected.integer().is_ok_and(|value| value == *number),
        Value::Float(number) => expected.number().is_ok_and(|value| value == *number),
        Value::Flag(flag) => expected.truth().is_ok_and(|value| value == *flag),
        _ => {
            let (Ok(actual), Ok(expected)) = (cell.string(), expected.string()) else {
                return false;
            };
            let (actual, expected) = if insensitive {
                (actual.to_lowercase(), expected.to_lowercase())
            } else {
                (actual, expected)
            };
            if partial {
                actual.contains(&expected)
            } else {
                actual == expected
            }
        }
    }
}

impl Field {
    fn parse(column: &str) -> Option<Self> {
        let mut parts = column.split_ascii_whitespace();
        let name = parts.next()?.to_owned();
        let kind = match parts.next() {
            None => FieldKind::Text(80),
            Some("char") => {
                let width = match parts.next() {
                    Some(width) => width.parse::<usize>().ok()?,
                    None => 80,
                };
                if width == 0 || width > MAX_TSV_BYTES {
                    return None;
                }
                FieldKind::Text(width)
            }
            Some("int") => FieldKind::Int,
            Some("float") => FieldKind::Float,
            Some("bool") => FieldKind::Flag,
            _ => return None,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(Self { name, kind })
    }

    fn value(&self, column: &str) -> Option<Value> {
        let trimmed = column.trim();
        Some(match self.kind {
            FieldKind::Int => Value::Int(if trimmed.is_empty() {
                0
            } else {
                trimmed.parse().ok()?
            }),
            FieldKind::Float => {
                let number: f64 = if trimmed.is_empty() {
                    0.0
                } else {
                    trimmed.parse().ok()?
                };
                if !number.is_finite() {
                    return None;
                }
                Value::Float(number)
            }
            FieldKind::Flag if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") => {
                Value::Flag(true)
            }
            FieldKind::Flag
                if trimmed.is_empty()
                    || trimmed == "0"
                    || trimmed.eq_ignore_ascii_case("false") =>
            {
                Value::Flag(false)
            }
            FieldKind::Flag => return None,
            FieldKind::Text(width) => {
                // LiveMaker measures text fields in half-width character units.
                Value::Str(truncate_text(column, width).to_owned())
            }
        })
    }

    /// Convert a value written by DBDirectSet* into the column's declared type.
    fn coerce(&self, value: Value) -> Result<Value, ScriptError> {
        Ok(match self.kind {
            FieldKind::Int => Value::Int(value.integer()?),
            FieldKind::Float => Value::Float(value.number()?),
            FieldKind::Flag => Value::Flag(value.truth()?),
            FieldKind::Text(width) => Value::Str(truncate_text(&value.string()?, width).to_owned()),
        })
    }
}

/// Cut a text field at the declared half-width unit budget.
fn truncate_text(text: &str, mut width: usize) -> &str {
    text.char_indices()
        .find_map(|(index, ch)| {
            let units = if ch.is_ascii() || ('\u{ff61}'..='\u{ff9f}').contains(&ch) {
                1
            } else {
                2
            };
            if units > width {
                Some(&text[..index])
            } else {
                width -= units;
                None
            }
        })
        .unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::{
        expression::{Expression, Operand, Operation},
        Vm,
    };
    use std::sync::Arc;

    fn call(vm: &mut Vm, opcode: u8, args: Vec<Operand>) -> Value {
        vm.eval(&Expression(vec![Operation {
            opcode: 0x0b,
            destination: String::new(),
            function: Some(opcode),
            args,
        }]))
        .unwrap()
    }

    fn text(value: &str) -> Operand {
        Operand::Literal(Value::Str(value.into()))
    }

    fn create(vm: &mut Vm, name: &str, status: bool) -> Value {
        call(
            vm,
            0x57,
            vec![text(name), Operand::Literal(Value::Flag(status))],
        )
    }

    fn table_info(vm: &mut Vm, index: i32) -> Value {
        call(
            vm,
            0xa0,
            vec![
                Operand::Literal(Value::Int(index)),
                Operand::Variable("name".into()),
                Operand::Variable("status".into()),
            ],
        )
    }

    #[test]
    fn loads_populated_windows_932_tsv_with_typed_columns() {
        let mut vm = Vm::new("start.lsb").unwrap();
        let source = "名前 char 5\t年齢 int\t視力 float\t眼鏡 bool\t備考\r\n太郎ｱ子\t20\t2.0\tFALSE\t A \r\n花子\t18\t0.1\tTRUE\t\r\n";
        let (encoded, _, errors) = encoding_rs::SHIFT_JIS.encode(source);
        assert!(!errors);
        vm.insert_text_resource("DB/People.TSV", &encoded).unwrap();
        assert_eq!(create(&mut vm, "people", false), Value::Flag(true));
        assert_eq!(
            call(&mut vm, 0x6b, vec![text("db\\people.tsv")]),
            Value::Flag(true)
        );
        let table = &vm.database.tables[0].data;
        assert_eq!(table.fields.len(), 5);
        assert_eq!(table.fields[0].name, "名前");
        assert!(matches!(table.fields[4].kind, FieldKind::Text(80)));
        assert_eq!(
            table.rows,
            [
                vec![
                    Value::Str("太郎ｱ".into()),
                    Value::Int(20),
                    Value::Float(2.0),
                    Value::Flag(false),
                    Value::Str(" A ".into()),
                ],
                vec![
                    Value::Str("花子".into()),
                    Value::Int(18),
                    Value::Float(0.1),
                    Value::Flag(true),
                    Value::Str(String::new()),
                ],
            ]
        );
    }

    #[test]
    fn preserves_the_header_of_a_table_with_no_records() {
        let mut vm = Vm::new("start.lsb").unwrap();
        vm.insert_text_resource(
            "グラフィック/名前/名前.TXT",
            b"\x89\xe6\x91\x9c\t\x95\xb6\x8e\x9a\x97\xf1\r\n",
        )
        .unwrap();
        vm.insert_text_resource("empty.tsv", b"").unwrap();
        vm.insert_text_resource("invalid.tsv", b"field int\r\ninvalid\r\n")
            .unwrap();
        assert_eq!(create(&mut vm, "DB名前代替", false), Value::Flag(true));
        assert_eq!(
            call(&mut vm, 0x6b, vec![text("グラフィック\\名前\\名前.txt")]),
            Value::Flag(true)
        );
        for file in ["empty.tsv", "invalid.tsv", "missing.tsv"] {
            assert_eq!(call(&mut vm, 0x6b, vec![text(file)]), Value::Flag(false));
        }
        let table = &vm.database.tables[0].data;
        assert!(table.rows.is_empty());
        let fields: Vec<_> = table
            .fields
            .iter()
            .map(|field| field.name.as_str())
            .collect();
        assert_eq!(fields, ["画像", "文字列"]);
    }

    #[test]
    fn enumerates_and_deletes_tables_with_vm_local_state() {
        let mut vm = Vm::new("start.lsb").unwrap();
        let mut other_vm = Vm::new("start.lsb").unwrap();
        assert_eq!(create(&mut vm, "game", false), Value::Flag(true));
        assert_eq!(create(&mut vm, "status", true), Value::Flag(true));
        assert_eq!(create(&mut vm, "game", true), Value::Flag(false));
        assert_eq!(call(&mut vm, 0x9f, vec![]), Value::Int(2));
        assert_eq!(call(&mut other_vm, 0x9f, vec![]), Value::Int(0));

        vm.variables.enter_frame();
        vm.variables
            .declare_scoped("name".into(), 4, Value::Empty, 2)
            .unwrap();
        vm.variables
            .declare_scoped("status".into(), 3, Value::Empty, 2)
            .unwrap();
        assert_eq!(table_info(&mut vm, 1), Value::Flag(true));
        assert_eq!(
            vm.variables.get("name").unwrap(),
            &Value::Str("status".into())
        );
        assert_eq!(vm.variables.get("status").unwrap(), &Value::Flag(true));
        assert_eq!(table_info(&mut vm, -1), Value::Flag(false));
        assert_eq!(table_info(&mut vm, 2), Value::Flag(false));
        assert_eq!(
            vm.variables.get("name").unwrap(),
            &Value::Str("status".into())
        );
        assert_eq!(vm.variables.get("status").unwrap(), &Value::Flag(true));
        vm.variables.leave_frame();
        assert!(vm.variables.get("name").is_err());

        assert_eq!(call(&mut vm, 0x75, vec![text("game")]), Value::Flag(true));
        assert_eq!(table_info(&mut vm, 0), Value::Flag(true));
        assert_eq!(
            vm.variables.get("name").unwrap(),
            &Value::Str("status".into())
        );
        assert_eq!(call(&mut vm, 0x75, vec![]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x75, vec![]), Value::Flag(false));
        assert_eq!(call(&mut vm, 0x9f, vec![]), Value::Int(0));
    }

    fn number(value: i32) -> Operand {
        Operand::Literal(Value::Int(value))
    }

    fn boolean(value: bool) -> Operand {
        Operand::Literal(Value::Flag(value))
    }

    fn list(values: Vec<Value>) -> Operand {
        Operand::Literal(Value::Array(Arc::new(values)))
    }

    fn strings(values: &[&str]) -> Operand {
        list(values.iter().map(|value| Value::Str((*value).into())).collect())
    }

    fn direct(vm: &mut Vm, opcode: u8, args: Vec<Operand>) -> Value {
        call(vm, opcode, args)
    }

    /// Populate the table used by the direct-access tests.
    fn names(vm: &mut Vm) {
        let source = "名前 char 10\t年齢 int\t視力 float\t眼鏡 bool\t性別 char 2\r\n\
                      太郎ｱ\t20\t2.0\tFALSE\tM\r\n\
                      花子\t18\t0.1\tTRUE\tF\r\n\
                      Taro\t30\t1.5\tFALSE\tM\r\n";
        let (encoded, _, errors) = encoding_rs::SHIFT_JIS.encode(source);
        assert!(!errors);
        vm.insert_text_resource("DB/People.TSV", &encoded).unwrap();
        assert_eq!(create(vm, "people", false), Value::Flag(true));
        assert_eq!(call(vm, 0x6b, vec![text("db\\people.tsv")]), Value::Flag(true));
    }

    #[test]
    fn direct_getters_read_typed_columns_and_default_on_missing_rows() {
        let mut vm = Vm::new("start.lsb").unwrap();
        names(&mut vm);
        let get = |vm: &mut Vm, opcode, field: &str, value: &str, result: &str, default: Value| {
            direct(
                vm,
                opcode,
                vec![
                    text("people"),
                    text(field),
                    text(value),
                    boolean(false),
                    boolean(false),
                    text(result),
                    Operand::Literal(default),
                ],
            )
        };
        assert_eq!(
            get(&mut vm, 0x72, "名前", "花子", "性別", Value::Str("x".into())),
            Value::Str("F".into())
        );
        assert_eq!(
            get(&mut vm, 0x6c, "名前", "太郎ｱ", "年齢", Value::Int(-1)),
            Value::Int(20)
        );
        assert_eq!(
            get(&mut vm, 0x6e, "名前", "花子", "視力", Value::Float(9.0)),
            Value::Float(0.1)
        );
        assert_eq!(
            get(&mut vm, 0x70, "名前", "花子", "眼鏡", Value::Flag(false)),
            Value::Flag(true)
        );
        // Missing row, table, field and value all return the default.
        assert_eq!(
            get(&mut vm, 0x6c, "名前", "誰か", "年齢", Value::Int(-1)),
            Value::Int(-1)
        );
        assert_eq!(
            get(&mut vm, 0x6c, "名前", "花子", "体重", Value::Int(-2)),
            Value::Int(-2)
        );
        assert_eq!(
            direct(
                &mut vm,
                0x72,
                vec![
                    text("missing"),
                    text("名前"),
                    text("花子"),
                    boolean(false),
                    boolean(false),
                    text("性別"),
                    text("?"),
                ],
            ),
            Value::Str("?".into())
        );
    }

    #[test]
    fn direct_getters_honor_case_insensitivity_partial_match_and_arrays() {
        let mut vm = Vm::new("start.lsb").unwrap();
        names(&mut vm);
        let get_int = |vm: &mut Vm, name: &str, insensitive: bool, partial: bool| {
            direct(
                vm,
                0x6c,
                vec![
                    text("people"),
                    text("名前"),
                    text(name),
                    boolean(insensitive),
                    boolean(partial),
                    text("年齢"),
                    number(-1),
                ],
            )
        };
        assert_eq!(get_int(&mut vm, "taro", true, false), Value::Int(30));
        assert_eq!(get_int(&mut vm, "taro", false, false), Value::Int(-1));
        assert_eq!(get_int(&mut vm, "花", false, true), Value::Int(18));
        assert_eq!(get_int(&mut vm, "花", false, false), Value::Int(-1));
        // Two conditions are supplied as parallel arrays.
        assert_eq!(
            direct(
                &mut vm,
                0x72,
                vec![
                    text("people"),
                    strings(&["名前", "年齢"]),
                    list(vec![Value::Str("花子".into()), Value::Int(18)]),
                    boolean(false),
                    boolean(false),
                    text("性別"),
                    text("x"),
                ],
            ),
            Value::Str("F".into())
        );
    }

    #[test]
    fn direct_setters_replace_matching_rows_and_report_success() {
        let mut vm = Vm::new("start.lsb").unwrap();
        names(&mut vm);
        let set = |vm: &mut Vm, opcode, field: &str, value: &str, result: &str, new: Value| {
            direct(
                vm,
                opcode,
                vec![
                    text("people"),
                    text(field),
                    text(value),
                    boolean(false),
                    boolean(false),
                    text(result),
                    Operand::Literal(new),
                ],
            )
        };
        assert_eq!(
            set(&mut vm, 0x6d, "名前", "花子", "年齢", Value::Int(99)),
            Value::Flag(true)
        );
        assert_eq!(
            set(&mut vm, 0x6c, "名前", "花子", "年齢", Value::Int(0)),
            Value::Int(99)
        );
        assert_eq!(
            set(&mut vm, 0x73, "名前", "太郎ｱ", "性別", Value::Str("X".into())),
            Value::Flag(true)
        );
        assert_eq!(
            set(&mut vm, 0x72, "名前", "太郎ｱ", "性別", Value::Str("".into())),
            Value::Str("X".into())
        );
        assert_eq!(
            set(&mut vm, 0x71, "名前", "太郎ｱ", "眼鏡", Value::Flag(true)),
            Value::Flag(true)
        );
        assert_eq!(
            set(&mut vm, 0x70, "名前", "太郎ｱ", "眼鏡", Value::Flag(false)),
            Value::Flag(true)
        );
        assert_eq!(
            set(&mut vm, 0x6f, "名前", "Taro", "視力", Value::Float(3.5)),
            Value::Flag(true)
        );
        assert_eq!(
            set(&mut vm, 0x6e, "名前", "Taro", "視力", Value::Float(0.0)),
            Value::Float(3.5)
        );
        // No row, no field and unknown table report FALSE and change nothing.
        assert_eq!(
            set(&mut vm, 0x6d, "名前", "誰か", "年齢", Value::Int(1)),
            Value::Flag(false)
        );
        assert_eq!(
            set(&mut vm, 0x6d, "名前", "花子", "体重", Value::Int(1)),
            Value::Flag(false)
        );
    }
}
