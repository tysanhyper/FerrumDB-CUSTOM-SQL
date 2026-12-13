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

        let show = db.execute("SHOW TABLES;").unwrap();
        assert_eq!(
            show,
            QueryOutput::Rows {
                columns: vec![
                    "table_name".into(),
                    "columns".into(),
                    "heap_pages".into(),
                    "indexed_pk".into(),
                ],
                rows: vec![vec![
                    Value::Text("users".into()),
                    Value::Text("id INT PRIMARY KEY, name TEXT, active BOOL".into()),
                    Value::Int(1),
                    Value::Text("id".into()),
                ]],
                plan_used: "Catalog Lookup",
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

#[test]
fn inner_join_hash_join_works() {
    let path = temp_db_path("join");
    {
        let mut db = Database::open(&path).unwrap();
        db.execute("CREATE TABLE users (id INT PRIMARY KEY, name TEXT);")
            .unwrap();
        db.execute("CREATE TABLE orders (oid INT PRIMARY KEY, user_id INT, amount INT);")
            .unwrap();

        db.execute("INSERT INTO users VALUES (1, 'Alice');").unwrap();
        db.execute("INSERT INTO users VALUES (2, 'Bob');").unwrap();
        db.execute("INSERT INTO orders VALUES (100, 1, 50);").unwrap();
        db.execute("INSERT INTO orders VALUES (101, 1, 75);").unwrap();
        db.execute("INSERT INTO orders VALUES (102, 2, 20);").unwrap();

        let out = db
            .execute(
                "SELECT users.name, orders.amount FROM users INNER JOIN orders ON users.id = orders.user_id WHERE orders.amount >= 50 ORDER BY orders.amount ASC;",
            )
            .unwrap();

        assert_eq!(
            out,
            QueryOutput::Rows {
                columns: vec!["users.name".into(), "orders.amount".into()],
                rows: vec![
                    vec![Value::Text("Alice".into()), Value::Int(50)],
                    vec![Value::Text("Alice".into()), Value::Int(75)],
                ],
                plan_used: "HashJoin (Inner)",
            }
        );
    }
    let _ = std::fs::remove_file(path);
}

#[test]
fn wal_recovers_unflushed_writes_after_simulated_crash() {
    let path = temp_db_path("wal_crash");
    let wal_path = ferrumdb::storage::wal::Wal::path_for(&path);

    {
        let mut db = Database::open(&path).unwrap();
        db.execute("CREATE TABLE accounts (id INT PRIMARY KEY, owner TEXT, balance INT);")
            .unwrap();
        db.execute("INSERT INTO accounts VALUES (1, 'Alice', 100);")
            .unwrap();
        db.execute("INSERT INTO accounts VALUES (2, 'Bob', 200);")
            .unwrap();
        db.execute("UPDATE accounts SET balance = 250 WHERE id = 2;")
            .unwrap();

        // Simulate sudden process crash (`kill -9` / power loss):
        // Drop is NEVER called, so dirty heap & B+Tree pages in RAM are lost!
        std::mem::forget(db);
    }

    // Reopen database -> WAL must replay all 4 statements automatically!
    {
        let mut db = Database::open(&path).unwrap();
        let out = db
            .execute("SELECT id, owner, balance FROM accounts ORDER BY id ASC;")
            .unwrap();
        assert_eq!(
            out,
            QueryOutput::Rows {
                columns: vec!["id".into(), "owner".into(), "balance".into()],
                rows: vec![
                    vec![Value::Int(1), Value::Text("Alice".into()), Value::Int(100)],
                    vec![Value::Int(2), Value::Text("Bob".into()), Value::Int(250)],
                ],
                plan_used: "SeqScan (Full Table)",
            }
        );
    }

    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(wal_path);
}

#[test]
fn transactions_commit_and_rollback_atomically() {
    let path = temp_db_path("tx");
    let wal_path = ferrumdb::storage::wal::Wal::path_for(&path);

    {
        let mut db = Database::open(&path).unwrap();
        db.execute("CREATE TABLE bank (id INT PRIMARY KEY, balance INT);")
            .unwrap();
        db.execute("INSERT INTO bank VALUES (1, 100);").unwrap();

        // 1. Rollback discards uncommitted changes
        db.execute("BEGIN;").unwrap();
        db.execute("UPDATE bank SET balance = 999 WHERE id = 1;")
            .unwrap();
        db.execute("INSERT INTO bank VALUES (2, 500);").unwrap();
        db.execute("ROLLBACK;").unwrap();

        let out = db
            .execute("SELECT id, balance FROM bank ORDER BY id ASC;")
            .unwrap();
        assert_eq!(
            out,
            QueryOutput::Rows {
                columns: vec!["id".into(), "balance".into()],
                rows: vec![vec![Value::Int(1), Value::Int(100)]],
                plan_used: "SeqScan (Full Table)",
            }
        );

        // 2. Commit persists changes durably
        db.execute("BEGIN;").unwrap();
        db.execute("UPDATE bank SET balance = 50 WHERE id = 1;")
            .unwrap();
        db.execute("INSERT INTO bank VALUES (2, 150);").unwrap();
        db.execute("COMMIT;").unwrap();

        let out = db
            .execute("SELECT id, balance FROM bank ORDER BY id ASC;")
            .unwrap();
        assert_eq!(
            out,
            QueryOutput::Rows {
                columns: vec!["id".into(), "balance".into()],
                rows: vec![
                    vec![Value::Int(1), Value::Int(50)],
                    vec![Value::Int(2), Value::Int(150)],
                ],
                plan_used: "SeqScan (Full Table)",
            }
        );
    }

    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(wal_path);
}
