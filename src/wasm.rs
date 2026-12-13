//! Minimal zero-dependency WebAssembly FFI bridge for the Vercel SQL Playground.

use std::alloc::{alloc, dealloc, Layout};
use std::cell::RefCell;

use crate::catalog::schema::TableSchema;
use crate::executor::engine::{Database, QueryOutput};
use crate::executor::tuple::Value;

thread_local! {
    static DB: RefCell<Option<Database>> = const { RefCell::new(None) };
    static LAST_RESPONSE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[no_mangle]
pub extern "C" fn ferrum_init() -> u32 {
    match Database::open("wasm_mem.fdb") {
        Ok(db) => {
            DB.with(|cell| *cell.borrow_mut() = Some(db));
            1
        }
        Err(_) => 0,
    }
}

#[no_mangle]
pub extern "C" fn ferrum_alloc(len: usize) -> *mut u8 {
    if len == 0 {
        return std::ptr::null_mut();
    }
    let layout = Layout::from_size_align(len, 1).unwrap();
    unsafe { alloc(layout) }
}

#[no_mangle]
pub extern "C" fn ferrum_free(ptr: *mut u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let layout = Layout::from_size_align(len, 1).unwrap();
    unsafe { dealloc(ptr, layout) }
}

#[no_mangle]
pub extern "C" fn ferrum_exec(ptr: *const u8, len: usize) -> *const u8 {
    let sql = unsafe {
        let slice = std::slice::from_raw_parts(ptr, len);
        String::from_utf8_lossy(slice).into_owned()
    };

    let json = DB.with(|cell| {
        let mut guard = cell.borrow_mut();
        if guard.is_none() {
            *guard = Database::open("wasm_mem.fdb").ok();
        }
        let Some(db) = guard.as_mut() else {
            return r#"{"ok":false,"error":"Failed to initialize database"}"#.to_string();
        };

        match db.execute(&sql) {
            Ok(QueryOutput::Message(msg)) => {
                format!(r#"{{"ok":true,"type":"message","message":{}}}"#, json_str(&msg))
            }
            Ok(QueryOutput::Rows {
                columns,
                rows,
                plan_used,
            }) => {
                let cols_json: Vec<String> = columns.iter().map(|c| json_str(c)).collect();
                let rows_json: Vec<String> = rows
                    .iter()
                    .map(|r| {
                        let cells: Vec<String> = r.iter().map(value_to_json).collect();
                        format!("[{}]", cells.join(","))
                    })
                    .collect();
                format!(
                    r#"{{"ok":true,"type":"rows","columns":[{}],"rows":[{}],"plan":{}}}"#,
                    cols_json.join(","),
                    rows_json.join(","),
                    json_str(plan_used)
                )
            }
            Err(e) => format!(r#"{{"ok":false,"error":{}}}"#, json_str(&e.to_string())),
        }
    });

    store_response(&json)
}

#[no_mangle]
pub extern "C" fn ferrum_tables() -> *const u8 {
    let json = DB.with(|cell| {
        let guard = cell.borrow();
        let Some(db) = guard.as_ref() else {
            return "[]".to_string();
        };
        let items: Vec<String> = db
            .list_tables()
            .into_iter()
            .map(|t| {
                let cols: Vec<String> = t
                    .columns
                    .iter()
                    .map(|c| {
                        let pk = if c.is_primary_key { " PK" } else { "" };
                        format!(
                            "{} {}{}",
                            c.name,
                            TableSchema::column_type_name(&c.data_type),
                            pk
                        )
                    })
                    .collect();
                format!(
                    r#"{{"name":{},"columns":{},"pages":{}}}"#,
                    json_str(&t.name),
                    json_str(&cols.join(", ")),
                    t.heap_pages.len()
                )
            })
            .collect();
        format!("[{}]", items.join(","))
    });
    store_response(&json)
}

fn store_response(json: &str) -> *const u8 {
    let bytes = json.as_bytes();
    LAST_RESPONSE.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        buf.extend_from_slice(bytes);
        buf.as_ptr()
    })
}

fn value_to_json(v: &Value) -> String {
    match v {
        Value::Int(n) => n.to_string(),
        Value::Text(s) => json_str(s),
        Value::Bool(b) => b.to_string(),
    }
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
