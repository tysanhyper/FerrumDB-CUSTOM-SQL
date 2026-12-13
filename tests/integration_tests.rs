use std::time::{SystemTime, UNIX_EPOCH};

use ferrumdb::executor::engine::{Database, QueryOutput};
use ferrumdb::executor::tuple::Value;

fn temp_db_path(name: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("ferrumdb_int_{name}_{nanos}.fdb"))
}

#[test]
fn end_to_end_sql_index_scan_and_persistence() {
    let path = temp_db_path("e2e");

    {
        let mut db = Database::open(&path).unwrap();
        db.execute("CREATE TABLE users (id INT PRIMARY KEY, name TEXT, active BOOL);")
            .unwrap();

        db.execute("INSERT INTO users VALUES (10, 'Alice', true);")
            .unwrap();
        db.execute("INSERT INTO users VALUES (5, 'Bob', false);")
            .unwrap();
        db.execute("INSERT INTO users VALUES (20, 'Charlie', true);")
            .unwrap();

        // Point lookup on PRIMARY KEY -> must use IndexScan!
        let out = db
            .execute("SELECT name, active FROM users WHERE id = 10;")
            .unwrap();
        assert_eq!(
            out,
            QueryOutput::Rows {
                columns: vec!["name".into(), "active".into()],
                rows: vec![vec![Value::Text("Alice".into()), Value::Bool(true)]],
                plan_used: "IndexScan (B+Tree Point)",
            }
        );

        // Non-indexed column -> must use SeqScan!
        let out = db
            .execute("SELECT id FROM users WHERE active = true ORDER BY id DESC;")
            .unwrap();
        assert_eq!(
            out,
            QueryOutput::Rows {
                columns: vec!["id".into()],
                rows: vec![vec![Value::Int(20)], vec![Value::Int(10)]],
                plan_used: "SeqScan (Full Table)",
            }
        );

        // Compound AND/OR with parentheses
        let out = db
            .execute("SELECT name FROM users WHERE active = true AND (id = 5 OR id = 20);")
            .unwrap();
        assert_eq!(
            out,
            QueryOutput::Rows {
                columns: vec!["name".into()],
                rows: vec![vec![Value::Text("Charlie".into())]],
                plan_used: "SeqScan (Full Table)",
            }
        );

        // Delete row id=5
        let del = db.execute("DELETE FROM users WHERE id = 5;").unwrap();
        assert_eq!(del, QueryOutput::Message("1 row(s) deleted.".into()));

        // Update row id=20 (changes name from 'Charlie' to 'Charles')
        let upd = db
            .execute("UPDATE users SET name = 'Charles' WHERE id = 20;")
            .unwrap();
        assert_eq!(upd, QueryOutput::Message("1 row(s) updated.".into()));

        db.flush().unwrap();
    }

    // Reopen from disk and verify data + B+Tree index survived!
    {
        let mut db = Database::open(&path).unwrap();
        let out = db
            .execute("SELECT id, name FROM users ORDER BY id ASC;")
            .unwrap();
        assert_eq!(
            out,
            QueryOutput::Rows {
                columns: vec!["id".into(), "name".into()],
                rows: vec![
                    vec![Value::Int(10), Value::Text("Alice".into())],
                    vec![Value::Int(20), Value::Text("Charles".into())],
                ],
                plan_used: "SeqScan (Full Table)",
            }
        );

        // Deleted key must not return a row even via IndexScan!
        let gone = db.execute("SELECT name FROM users WHERE id = 5;").unwrap();
        assert_eq!(
            gone,
            QueryOutput::Rows {
                columns: vec!["name".into()],
                rows: vec![],
                plan_used: "IndexScan (B+Tree Point)",
            }
        );
    }

    let _ = std::fs::remove_file(path);
}
