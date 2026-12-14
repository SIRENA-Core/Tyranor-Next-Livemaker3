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
const MAX_FIELDS: usize = 512;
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
    cursor: usize,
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
    cursor: usize,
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
            (0x58, [name]) => Value::Flag(self.set_active(&name.string()?)),
            (0x59, [name, kind]) => {
                Value::Flag(self.add_field(name.string()?, kind.integer()?, 0))
            }
            (0x59, [name, kind, size]) => {
                Value::Flag(self.add_field(name.string()?, kind.integer()?, size.integer()?))
            }
            (0x5a, [index]) => Value::Flag(self.set_rec_no(index.integer()?)),
            (0x5b, []) => Value::Flag(self.insert_row()),
            (0x5b, values) => Value::Flag(self.insert_row_with_values(values)?),
            (0x5c, []) => Value::Flag(self.delete_row()),
            (0x5d, [field]) => self.get_cursor_cell(&field.string()?, DirectKind::Int),
            (0x5e, [field, value]) => {
                Value::Flag(self.set_cursor_cell(&field.string()?, value.clone())?)
            }
            (0x5f, [field]) => self.get_cursor_cell(&field.string()?, DirectKind::Float),
            (0x60, [field, value]) => {
                Value::Flag(self.set_cursor_cell(&field.string()?, value.clone())?)
            }
            (0x61, [field]) => self.get_cursor_cell(&field.string()?, DirectKind::Flag),
            (0x62, [field, value]) => {
                Value::Flag(self.set_cursor_cell(&field.string()?, value.clone())?)
            }
            (0x63, [field]) => self.get_cursor_cell(&field.string()?, DirectKind::Text),
            (0x64, [field, value]) => {
                Value::Flag(self.set_cursor_cell(&field.string()?, value.clone())?)
            }
            (0x65, []) => Value::Int(self.record_count(None)),
            (0x65, [name]) => Value::Int(self.record_count(Some(&name.string()?))),
            (0x66, []) => Value::Flag(self.find_first()),
            (0x67, []) => Value::Flag(self.find_last()),
            (0x68, []) => Value::Flag(self.find_next()),
            (0x69, []) => Value::Flag(self.find_prior()),
            (0x6a, [fields, values]) => Value::Flag(self.locate(fields, values, false, false)?),
            (0x6a, [fields, values, insensitive]) => {
                Value::Flag(self.locate(fields, values, insensitive.truth()?, false)?)
            }
            (0x6a, [fields, values, insensitive, partial]) => Value::Flag(self.locate(
                fields,
                values,
                insensitive.truth()?,
                partial.truth()?,
            )?),
            (0x6b, [path]) => {
                let source = key(&path.string()?)
                    .ok()
                    .and_then(|path| resources.get(&path));
                Value::Flag(source.is_some_and(|source| self.load_tsv(source)))
            }
            (0x74, [dst]) => Value::Flag(self.copy_active_rows_to(&dst.string()?, None)?),
            (0x74, [src, dst]) => Value::Flag(self.copy_table(&src.string()?, dst.string()?, None)),
            (0x74, [src, dst, status]) => {
                Value::Flag(self.copy_table(&src.string()?, dst.string()?, Some(status.truth()?)))
            }
            (0x74, [dst, fields, values, rest @ ..]) if rest.len() <= 2 => {
                let insensitive = rest.first().map(Value::truth).transpose()?.unwrap_or(false);
                let partial = rest.get(1).map(Value::truth).transpose()?.unwrap_or(false);
                Value::Flag(self.copy_active_rows_to(
                    &dst.string()?,
                    Some((fields, values, insensitive, partial)),
                )?)
            }
            (0x75, []) => Value::Flag(self.delete(self.active)),
            (0x75, [name]) => {
                let name = name.string()?;
                let index = self.tables.iter().position(|table| table.name == name);
                Value::Flag(self.delete(index))
            }
            // DBInsertTable(srcTable[, condFields, condVals[, insensitive[, partial]]])
            (0x76, [src]) => Value::Flag(self.insert_table(&src.string()?, None)?),
            (0x76, [src, fields, values, rest @ ..]) if rest.len() <= 2 => {
                let insensitive = rest.first().map(Value::truth).transpose()?.unwrap_or(false);
                let partial = rest.get(1).map(Value::truth).transpose()?.unwrap_or(false);
                Value::Flag(self.insert_table(
                    &src.string()?,
                    Some((fields, values, insensitive, partial)),
                )?)
            }
            // DBCopy(dstTable): append current record of active table into dstTable.
            (0x77, [dst]) => Value::Flag(self.copy_active_record(&dst.string()?)),
            (0x78, []) => Value::Flag(self.clear_table(self.active)),
            (0x78, [name]) => {
                let name = name.string()?;
                let index = self.tables.iter().position(|table| table.name == name);
                Value::Flag(self.clear_table(index))
            }
            // DBSort(fieldNames[, reverseFlags])
            (0x79, [fields]) => Value::Flag(self.sort_active(fields, None)?),
            (0x79, [fields, reverse]) => Value::Flag(self.sort_active(fields, Some(reverse))?),
            (0x7a, []) => Value::Str(
                self.active
                    .and_then(|idx| self.tables.get(idx))
                    .map(|table| table.name.clone())
                    .unwrap_or_default(),
            ),
            (0x7b, []) => Value::Int(self.get_rec_no()),
            (0x7b, [name]) => Value::Int(self.get_rec_no_by_name(&name.string()?)),
            // DBClearRecord([tableName]): clear rows while keeping schema.
            (0x7c, []) => Value::Flag(self.clear_table(self.active)),
            (0x7c, [name]) => {
                let name = name.string()?;
                let index = self.tables.iter().position(|table| table.name == name);
                Value::Flag(self.clear_table(index))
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
            cursor: 0,
            data: TableData::default(),
        });
        true
    }

    fn set_active(&mut self, name: &str) -> bool {
        let Some(index) = self.tables.iter().position(|table| table.name == name) else {
            return false;
        };
        self.active = Some(index);
        true
    }

    fn add_field(&mut self, name: String, kind: i32, size: i32) -> bool {
        let Some(active) = self.active else {
            return false;
        };
        if name.is_empty() || name.len() > MAX_TABLE_NAME_BYTES {
            return false;
        }
        let field_kind = match kind {
            1 => FieldKind::Int,
            2 => FieldKind::Float,
            3 => FieldKind::Flag,
            4 => FieldKind::Text(size.max(0) as usize),
            _ => return false,
        };
        let table = &mut self.tables[active];
        if table.data.fields.len() >= MAX_FIELDS
            || table.data.fields.iter().any(|f| f.name == name)
        {
            return false;
        }
        let default_val = match field_kind {
            FieldKind::Int => Value::Int(0),
            FieldKind::Float => Value::Float(0.0),
            FieldKind::Flag => Value::Flag(false),
            FieldKind::Text(_) => Value::Str(String::new()),
        };
        let before = table.data.memory_size();
        table.data.fields.push(Field {
            name,
            kind: field_kind,
        });
        for row in &mut table.data.rows {
            row.push(default_val.clone());
        }
        let after = table.data.memory_size();
        self.data_bytes = self.data_bytes + after - before;
        true
    }

    fn set_rec_no(&mut self, index: i32) -> bool {
        let Some(active) = self.active else {
            return false;
        };
        let table = &mut self.tables[active];
        if index < 0 || (index as usize) >= table.data.rows.len() {
            return false;
        }
        table.cursor = index as usize;
        true
    }

    fn get_rec_no(&self) -> i32 {
        let Some(table) = self.active.and_then(|idx| self.tables.get(idx)) else {
            return -1;
        };
        if table.data.rows.is_empty() || table.cursor >= table.data.rows.len() {
            return -1;
        }
        table.cursor as i32
    }

    fn get_rec_no_by_name(&self, name: &str) -> i32 {
        let Some(table) = self.tables.iter().find(|t| t.name == name) else {
            return -1;
        };
        if table.data.rows.is_empty() || table.cursor >= table.data.rows.len() {
            return -1;
        }
        table.cursor as i32
    }

    fn insert_row_with_values(&mut self, values: &[Value]) -> Result<bool, ScriptError> {
        let Some(active) = self.active else {
            return Ok(false);
        };
        let table = &mut self.tables[active];
        if table.data.rows.len() >= MAX_ROWS {
            return Ok(false);
        }
        let mut row = Vec::with_capacity(table.data.fields.len());
        for (idx, field) in table.data.fields.iter().enumerate() {
            let cell = match values.get(idx) {
                Some(val) => field.coerce(val.clone())?,
                None => match field.kind {
                    FieldKind::Int => Value::Int(0),
                    FieldKind::Float => Value::Float(0.0),
                    FieldKind::Flag => Value::Flag(false),
                    FieldKind::Text(_) => Value::Str(String::new()),
                },
            };
            row.push(cell);
        }
        let added = row_size(&row);
        if self.data_bytes + added > MAX_DATABASE_BYTES {
            return Ok(false);
        }
        table.cursor = table.data.rows.len();
        table.data.rows.push(row);
        self.data_bytes += added;
        Ok(true)
    }

    fn insert_row(&mut self) -> bool {
        let Some(active) = self.active else {
            return false;
        };
        let table = &mut self.tables[active];
        if table.data.rows.len() >= MAX_ROWS {
            return false;
        }
        let row: Vec<Value> = table
            .data
            .fields
            .iter()
            .map(|field| match field.kind {
                FieldKind::Int => Value::Int(0),
                FieldKind::Float => Value::Float(0.0),
                FieldKind::Flag => Value::Flag(false),
                FieldKind::Text(_) => Value::Str(String::new()),
            })
            .collect();
        let added = row_size(&row);
        if self.data_bytes + added > MAX_DATABASE_BYTES {
            return false;
        }
        table.cursor = table.data.rows.len();
        table.data.rows.push(row);
        self.data_bytes += added;
        true
    }

    fn delete_row(&mut self) -> bool {
        let Some(active) = self.active else {
            return false;
        };
        let table = &mut self.tables[active];
        if table.cursor >= table.data.rows.len() {
            return false;
        }
        let removed = table.data.rows.remove(table.cursor);
        self.data_bytes = self.data_bytes.saturating_sub(row_size(&removed));
        if table.cursor >= table.data.rows.len() && !table.data.rows.is_empty() {
            table.cursor = table.data.rows.len() - 1;
        }
        true
    }

    fn get_cursor_cell(&self, field: &str, kind: DirectKind) -> Value {
        let default = match kind {
            DirectKind::Int => Value::Int(0),
            DirectKind::Float => Value::Float(0.0),
            DirectKind::Flag => Value::Flag(false),
            DirectKind::Text => Value::Str(String::new()),
        };
        let Some(table) = self.active.and_then(|idx| self.tables.get(idx)) else {
            return default;
        };
        let Some(row) = table.data.rows.get(table.cursor) else {
            return default;
        };
        let Some(col) = table.data.field_index(field) else {
            return default;
        };
        kind.read(&row[col])
    }

    fn set_cursor_cell(&mut self, field: &str, value: Value) -> Result<bool, ScriptError> {
        let Some(active) = self.active else {
            return Ok(false);
        };
        let table = &mut self.tables[active];
        if table.cursor >= table.data.rows.len() {
            return Ok(false);
        }
        let Some(col) = table.data.field_index(field) else {
            return Ok(false);
        };
        let coerced = table.data.fields[col].coerce(value)?;
        let before = table.data.memory_size();
        table.data.rows[table.cursor][col] = coerced;
        let after = table.data.memory_size();
        self.data_bytes = self.data_bytes + after - before;
        Ok(true)
    }

    fn record_count(&self, name: Option<&str>) -> i32 {
        let table = match name {
            Some(name) if !name.is_empty() => self.tables.iter().find(|t| t.name == name),
            _ => self.active.and_then(|idx| self.tables.get(idx)),
        };
        table.map_or(0, |t| t.data.rows.len() as i32)
    }

    fn find_first(&mut self) -> bool {
        let Some(active) = self.active else {
            return false;
        };
        let table = &mut self.tables[active];
        table.cursor = 0;
        !table.data.rows.is_empty()
    }

    fn find_last(&mut self) -> bool {
        let Some(active) = self.active else {
            return false;
        };
        let table = &mut self.tables[active];
        if table.data.rows.is_empty() {
            table.cursor = 0;
            return false;
        }
        table.cursor = table.data.rows.len() - 1;
        true
    }

    fn find_next(&mut self) -> bool {
        let Some(active) = self.active else {
            return false;
        };
        let table = &mut self.tables[active];
        if table.cursor + 1 < table.data.rows.len() {
            table.cursor += 1;
            true
        } else {
            table.cursor = table.data.rows.len();
            false
        }
    }

    fn find_prior(&mut self) -> bool {
        let Some(active) = self.active else {
            return false;
        };
        let table = &mut self.tables[active];
        if table.cursor > 0 && !table.data.rows.is_empty() {
            table.cursor = (table.cursor - 1).min(table.data.rows.len() - 1);
            true
        } else {
            false
        }
    }

    fn locate(
        &mut self,
        fields: &Value,
        values: &Value,
        insensitive: bool,
        partial: bool,
    ) -> Result<bool, ScriptError> {
        let Some(active) = self.active else {
            return Ok(false);
        };
        let fields = string_list(fields)?;
        let values = value_list(values);
        if fields.is_empty() || fields.len() != values.len() {
            return Ok(false);
        }
        let table = &mut self.tables[active];
        let Some(index) = table
            .data
            .rows
            .iter()
            .position(|row| row_matches(&table.data, row, &fields, &values, insensitive, partial))
        else {
            return Ok(false);
        };
        table.cursor = index;
        Ok(true)
    }

    fn copy_table(&mut self, src: &str, dst: String, status: Option<bool>) -> bool {
        if dst.is_empty()
            || dst.len() > MAX_TABLE_NAME_BYTES
            || self.tables.len() >= MAX_TABLES
            || self.tables.iter().any(|t| t.name == dst)
        {
            return false;
        }
        let Some(source) = self.tables.iter().find(|t| t.name == src) else {
            return false;
        };
        let mem = source.data.memory_size();
        if self.data_bytes + mem > MAX_DATABASE_BYTES {
            return false;
        }
        let cloned = Table {
            name: dst,
            status: status.unwrap_or(source.status),
            cursor: 0,
            data: TableData {
                fields: source
                    .data
                    .fields
                    .iter()
                    .map(|f| Field {
                        name: f.name.clone(),
                        kind: f.kind.clone(),
                    })
                    .collect(),
                rows: source.data.rows.clone(),
            },
        };
        self.data_bytes += mem;
        self.active = Some(self.tables.len());
        self.tables.push(cloned);
        true
    }

    fn copy_active_rows_to(
        &mut self,
        dst_name: &str,
        cond: Option<(&Value, &Value, bool, bool)>,
    ) -> Result<bool, ScriptError> {
        let Some(active_idx) = self.active else {
            return Ok(false);
        };
        let Some(dst_idx) = self.tables.iter().position(|t| t.name == dst_name) else {
            return Ok(false);
        };
        if active_idx == dst_idx {
            return Ok(false);
        }
        self.append_rows_between(active_idx, dst_idx, cond)
    }

    fn insert_table(
        &mut self,
        src_name: &str,
        cond: Option<(&Value, &Value, bool, bool)>,
    ) -> Result<bool, ScriptError> {
        let Some(dst_idx) = self.active else {
            return Ok(false);
        };
        let Some(src_idx) = self.tables.iter().position(|t| t.name == src_name) else {
            return Ok(false);
        };
        if src_idx == dst_idx {
            return Ok(false);
        }
        self.append_rows_between(src_idx, dst_idx, cond)
    }

    fn append_rows_between(
        &mut self,
        src_idx: usize,
        dst_idx: usize,
        cond: Option<(&Value, &Value, bool, bool)>,
    ) -> Result<bool, ScriptError> {
        let filter = match cond {
            Some((fields, values, insensitive, partial)) => {
                let fields = string_list(fields)?;
                let values = value_list(values);
                if fields.is_empty() || fields.len() != values.len() {
                    return Ok(false);
                }
                Some((fields, values, insensitive, partial))
            }
            None => None,
        };
        let src = &self.tables[src_idx];
        let dst = &self.tables[dst_idx];
        let mapping: Vec<Option<usize>> = dst
            .data
            .fields
            .iter()
            .enumerate()
            .map(|(col, field)| {
                src.data
                    .field_index(&field.name)
                    .or_else(|| (col < src.data.fields.len()).then_some(col))
            })
            .collect();
        let mut new_rows = Vec::new();
        let mut added_bytes = 0usize;
        for row in &src.data.rows {
            if let Some((ref fields, ref values, insensitive, partial)) = filter {
                if !row_matches(&src.data, row, fields, values, insensitive, partial) {
                    continue;
                }
            }
            if dst.data.rows.len() + new_rows.len() >= MAX_ROWS {
                return Ok(false);
            }
            let mut mapped = Vec::with_capacity(dst.data.fields.len());
            for (dst_col, src_col) in mapping.iter().enumerate() {
                let val = match src_col {
                    Some(c) => dst.data.fields[dst_col].coerce(row[*c].clone())?,
                    None => match dst.data.fields[dst_col].kind {
                        FieldKind::Int => Value::Int(0),
                        FieldKind::Float => Value::Float(0.0),
                        FieldKind::Flag => Value::Flag(false),
                        FieldKind::Text(_) => Value::Str(String::new()),
                    },
                };
                mapped.push(val);
            }
            added_bytes += row_size(&mapped);
            if self.data_bytes + added_bytes > MAX_DATABASE_BYTES {
                return Ok(false);
            }
            new_rows.push(mapped);
        }
        let dst = &mut self.tables[dst_idx];
        dst.data.rows.extend(new_rows);
        self.data_bytes += added_bytes;
        Ok(true)
    }

    fn copy_active_record(&mut self, dst_name: &str) -> bool {
        let Some(src_idx) = self.active else {
            return false;
        };
        let Some(dst_idx) = self.tables.iter().position(|t| t.name == dst_name) else {
            return false;
        };
        let src = &self.tables[src_idx];
        let Some(src_row) = src.data.rows.get(src.cursor) else {
            return false;
        };
        let dst = &self.tables[dst_idx];
        if dst.data.rows.len() >= MAX_ROWS {
            return false;
        }
        let mut mapped = Vec::with_capacity(dst.data.fields.len());
        for (col, field) in dst.data.fields.iter().enumerate() {
            let src_col = src
                .data
                .field_index(&field.name)
                .or_else(|| (col < src.data.fields.len()).then_some(col));
            let val = match src_col.and_then(|c| src_row.get(c)) {
                Some(v) => match field.coerce(v.clone()) {
                    Ok(c) => c,
                    Err(_) => return false,
                },
                None => match field.kind {
                    FieldKind::Int => Value::Int(0),
                    FieldKind::Float => Value::Float(0.0),
                    FieldKind::Flag => Value::Flag(false),
                    FieldKind::Text(_) => Value::Str(String::new()),
                },
            };
            mapped.push(val);
        }
        let added = row_size(&mapped);
        if self.data_bytes + added > MAX_DATABASE_BYTES {
            return false;
        }
        let dst = &mut self.tables[dst_idx];
        dst.cursor = dst.data.rows.len();
        dst.data.rows.push(mapped);
        self.data_bytes += added;
        true
    }

    fn sort_active(
        &mut self,
        fields_val: &Value,
        reverse_val: Option<&Value>,
    ) -> Result<bool, ScriptError> {
        let Some(active) = self.active else {
            return Ok(false);
        };
        let fields = string_list(fields_val)?;
        if fields.is_empty() {
            return Ok(false);
        }
        let reverses: Vec<bool> = match reverse_val {
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| v.truth().unwrap_or(false))
                .collect(),
            Some(scalar) => vec![scalar.truth()?],
            None => Vec::new(),
        };
        let table = &mut self.tables[active];
        let mut keys = Vec::with_capacity(fields.len());
        for (i, name) in fields.iter().enumerate() {
            let Some(col) = table.data.field_index(name) else {
                return Ok(false);
            };
            let desc = reverses.get(i).copied().unwrap_or_else(|| reverses.first().copied().unwrap_or(false));
            keys.push((col, desc));
        }
        table.data.rows.sort_by(|a, b| {
            for &(col, desc) in &keys {
                let ord = compare_db_values(&a[col], &b[col]);
                if ord != std::cmp::Ordering::Equal {
                    return if desc { ord.reverse() } else { ord };
                }
            }
            std::cmp::Ordering::Equal
        });
        table.cursor = 0;
        Ok(true)
    }

    fn clear_table(&mut self, index: Option<usize>) -> bool {
        let Some(index) = index else {
            return false;
        };
        let table = &mut self.tables[index];
        let before = table.data.memory_size();
        table.data.rows.clear();
        table.cursor = 0;
        let after = table.data.memory_size();
        self.data_bytes = self.data_bytes + after - before;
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
        table.cursor = 0;
        true
    }

    pub fn snapshot(&self) -> DatabaseSnapshot {
        let tables = self
            .tables
            .iter()
            .map(|table| TableSnapshot {
                name: table.name.clone(),
                status: table.status,
                cursor: table.cursor,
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
            let cursor = table_snap.cursor.min(data.rows.len());
            tables.push(Table {
                name: table_snap.name,
                status: table_snap.status,
                cursor,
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
        let kind = match parts.next().map(str::to_ascii_lowercase).as_deref() {
            None => FieldKind::Text(80),
            Some("char" | "cha" | "chr") => {
                let width = match parts.next() {
                    Some(width) => width.parse::<usize>().ok()?,
                    None => 80,
                };
                if width > MAX_TSV_BYTES {
                    return None;
                }
                FieldKind::Text(if width == 0 { MAX_TSV_BYTES } else { width })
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
                // LiveMaker measures text fields in half-width character units
                // and encodes line breaks in TSV text cells as literal `\n`.
                let unescaped = unescape_tsv_text(column);
                Value::Str(truncate_text(&unescaped, width).to_owned())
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

/// Convert LiveMaker TSV `\n` line-break escapes into real newlines while
/// leaving Windows asset paths (e.g. `foo\nav.gal`) untouched.
fn unescape_tsv_text(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("\\n") {
        return std::borrow::Cow::Borrowed(text);
    }
    let lower = text.trim().to_ascii_lowercase();
    let looks_like_path = [
        ".gal", ".ogg", ".wav", ".mp3", ".wmv", ".mpg", ".avi", ".lcm", ".lpm", ".lsb", ".lsc",
        ".txt", ".tsv", ".png", ".jpg", ".bmp", ".cur", ".ico",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext));
    if looks_like_path {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(text.replace("\\n", "\n"))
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

fn compare_db_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a, b) {
        (Value::Int(l), Value::Int(r)) => l.cmp(r),
        (Value::Float(l), Value::Float(r)) => l.total_cmp(r),
        (Value::Flag(l), Value::Flag(r)) => l.cmp(r),
        (Value::Str(l), Value::Str(r)) => l.cmp(r),
        _ => match (a.number(), b.number()) {
            (Ok(l), Ok(r)) => l.total_cmp(&r),
            _ => a
                .string()
                .unwrap_or_default()
                .cmp(&b.string().unwrap_or_default()),
        },
    }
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

    #[test]
    fn cursor_navigation_mutation_and_tolerant_tsv_parsing_work_end_to_end() {
        let mut vm = Vm::new("start.lsb").unwrap();
        let source = "No int\t項目 cha 50\t説明 CHR 0\t画像 CHA 120\r\n\
                      1\t注意\t一行目\\n二行目\tdir\\nav.gal\r\n\
                      2\t確認\t次へ\tdir\\next.gal\r\n";
        let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(source);
        vm.insert_text_resource("notes.tsv", &bytes).unwrap();

        assert_eq!(
            call(&mut vm, 0x57, vec![text("notes"), boolean(false)]),
            Value::Flag(true)
        );
        assert_eq!(call(&mut vm, 0x6b, vec![text("notes.tsv")]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x7a, vec![]), Value::Str("notes".into()));
        assert_eq!(call(&mut vm, 0x65, vec![]), Value::Int(2));
        assert_eq!(call(&mut vm, 0x66, vec![]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x7b, vec![]), Value::Int(0));
        // Literal \n in prose unescapes to newline; Windows asset paths stay intact.
        assert_eq!(
            call(&mut vm, 0x63, vec![text("説明")]),
            Value::Str("一行目\n二行目".into())
        );
        assert_eq!(
            call(&mut vm, 0x63, vec![text("画像")]),
            Value::Str("dir\\nav.gal".into())
        );
        // Next / Prior / Last / Locate / SetRecNo
        assert_eq!(call(&mut vm, 0x68, vec![]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x7b, vec![]), Value::Int(1));
        assert_eq!(call(&mut vm, 0x63, vec![text("項目")]), Value::Str("確認".into()));
        assert_eq!(call(&mut vm, 0x68, vec![]), Value::Flag(false));
        assert_eq!(call(&mut vm, 0x69, vec![]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x6a, vec![text("No"), Operand::Literal(Value::Int(2))]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x7b, vec![]), Value::Int(1));
        assert_eq!(call(&mut vm, 0x64, vec![text("項目"), text("更新")]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x63, vec![text("項目")]), Value::Str("更新".into()));
        // Copy / Insert / Delete / Clear + snapshot cursor preservation
        assert_eq!(call(&mut vm, 0x74, vec![text("notes"), text("copy")]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x58, vec![text("notes")]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x5a, vec![Operand::Literal(Value::Int(1))]), Value::Flag(true));
        let snap = vm.database.snapshot();
        let restored = Database::restore(snap).unwrap();
        assert_eq!(restored.get_rec_no(), 1);
        assert_eq!(call(&mut vm, 0x5b, vec![]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x65, vec![]), Value::Int(3));
        assert_eq!(call(&mut vm, 0x5c, vec![]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x65, vec![]), Value::Int(2));
        assert_eq!(call(&mut vm, 0x78, vec![text("copy")]), Value::Flag(true));
        assert_eq!(call(&mut vm, 0x65, vec![text("copy")]), Value::Int(0));
    }
}
