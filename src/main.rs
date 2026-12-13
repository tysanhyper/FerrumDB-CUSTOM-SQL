use std::io::{self, BufRead, Write};
use std::time::Instant;

use ferrumdb::catalog::schema::TableSchema;
use ferrumdb::executor::engine::{Database, QueryOutput};
use ferrumdb::executor::tuple::Value;

fn main() {
    let db_path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "ferrum.fdb".to_string());

    let mut db = match Database::open(&db_path) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("Failed to open database '{db_path}': {e}");
            std::process::exit(1);
        }
    };

    println!("FerrumDB v0.1.0 — Disk-backed SQL Engine ({db_path})");
    println!("Type SQL statements ending with ';' or meta-commands (.tables, .help, .exit)");

    let stdin = io::stdin();
    let mut buffer = String::new();

    loop {
        if buffer.trim().is_empty() {
            print!("ferrumdb> ");
        } else {
            print!("      ...> ");
        }
        io::stdout().flush().unwrap();

        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => break, // EOF
            Ok(_) => {}
            Err(e) => {
                eprintln!("Input error: {e}");
                break;
            }
        }

        let trimmed = line.trim();
        if buffer.trim().is_empty() && trimmed.starts_with('.') {
            match trimmed {
                ".exit" | ".quit" => break,
                ".help" => print_help(),
                ".tables" => print_tables(db.list_tables()),
                other => println!("Unknown meta-command: {other}. Try .help"),
            }
            continue;
        }

        buffer.push_str(&line);
        if !trimmed.ends_with(';') {
            continue;
        }

        let sql = std::mem::take(&mut buffer);
        let start = Instant::now();
        match db.execute(&sql) {
            Ok(QueryOutput::Message(msg)) => {
                println!("{msg} ({:.2} ms)", start.elapsed().as_secs_f64() * 1000.0);
            }
            Ok(QueryOutput::Rows {
                columns,
                rows,
                plan_used,
            }) => {
                print_table(&columns, &rows);
                println!(
                    "{} row(s) | Plan: {} | {:.2} ms",
                    rows.len(),
                    plan_used,
                    start.elapsed().as_secs_f64() * 1000.0
                );
            }
            Err(e) => println!("Error: {e}"),
        }
    }

    if let Err(e) = db.flush() {
        eprintln!("Error flushing database: {e}");
    }
    println!("Bye!");
}

fn print_help() {
    println!("Meta-commands:");
    println!("  .tables   List tables and schemas");
    println!("  .help     Show this help");
    println!("  .exit     Flush pages to disk and exit");
    println!("Supported SQL:");
    println!("  CREATE TABLE <name> (<col> <INT|TEXT|BOOL> [PRIMARY KEY], ...);");
    println!("  INSERT INTO <name> VALUES (<val>, ...);");
    println!("  SELECT <*|cols> FROM <name> [WHERE <col> <op> <val>] [ORDER BY <col> [ASC|DESC]] [LIMIT <n>];");
    println!("  UPDATE <name> SET <col> = <val> [WHERE <col> <op> <val>];");
    println!("  DELETE FROM <name> [WHERE <col> <op> <val>];");
    println!("  SHOW TABLES;");
    println!("  BEGIN; | COMMIT; | ROLLBACK;");
}

fn print_tables(tables: Vec<&TableSchema>) {
    if tables.is_empty() {
        println!("(no tables)");
        return;
    }
    for t in tables {
        let cols: Vec<String> = t
            .columns
            .iter()
            .map(|c| {
                let pk = if c.is_primary_key { " PRIMARY KEY" } else { "" };
                format!("{} {}{}", c.name, TableSchema::column_type_name(&c.data_type), pk)
            })
            .collect();
        println!("  {} ({}) [pages: {}]", t.name, cols.join(", "), t.heap_pages.len());
    }
}

fn format_value(v: &Value) -> String {
    match v {
        Value::Int(n) => n.to_string(),
        Value::Text(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
    }
}

fn print_table(columns: &[String], rows: &[Vec<Value>]) {
    let mut widths: Vec<usize> = columns.iter().map(|c| c.len()).collect();
    let str_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            r.iter()
                .enumerate()
                .map(|(i, v)| {
                    let s = format_value(v);
                    if s.len() > widths[i] {
                        widths[i] = s.len();
                    }
                    s
                })
                .collect()
        })
        .collect();

    let sep: String = widths
        .iter()
        .map(|w| "-".repeat(*w + 2))
        .collect::<Vec<_>>()
        .join("+");
    let sep = format!("+{sep}+");

    println!("{sep}");
    let header: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(i, c)| format!(" {:<width$} ", c, width = widths[i]))
        .collect();
    println!("|{}|", header.join("|"));
    println!("{sep}");

    for row in str_rows {
        let line: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(i, cell)| format!(" {:<width$} ", cell, width = widths[i]))
            .collect();
        println!("|{}|", line.join("|"));
    }
    println!("{sep}");
}
