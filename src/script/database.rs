use std::{collections::HashMap, mem::size_of};

use super::{expression::Value, key, ScriptError};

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

enum FieldKind {
    Int,
    Float,
    Flag,
    Text(usize),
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
            _ => return Ok(None),
        };
        Ok(Some(result))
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
}

impl TableData {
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
            FieldKind::Text(mut width) => {
                // LiveMaker measures text fields in half-width character units.
                let text = column
                    .char_indices()
                    .find_map(|(index, ch)| {
                        let units = if ch.is_ascii() || ('\u{ff61}'..='\u{ff9f}').contains(&ch) {
                            1
                        } else {
                            2
                        };
                        if units > width {
                            Some(&column[..index])
                        } else {
                            width -= units;
                            None
                        }
                    })
                    .unwrap_or(column);
                Value::Str(text.to_owned())
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::{
        expression::{Expression, Operand, Operation},
        Vm,
    };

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
}
