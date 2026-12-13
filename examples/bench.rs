use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ferrumdb::executor::engine::{Database, QueryOutput};

fn main() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ferrumdb_bench_{nanos}.fdb"));

    let row_count = 10_000;
    let mut db = Database::open(&path).unwrap();
    db.execute("CREATE TABLE items (id INT PRIMARY KEY, score INT, label TEXT);")
        .unwrap();

    let t_insert = Instant::now();
    for i in 1..=row_count {
        let sql = format!("INSERT INTO items VALUES ({i}, {i}, 'item_{i}');");
        db.execute(&sql).unwrap();
    }
    db.flush().unwrap();
    let insert_ms = t_insert.elapsed().as_secs_f64() * 1000.0;
    println!("Inserted {row_count} rows (with B+Tree index) in {insert_ms:.2} ms");

    // 1. Sequential Scan (non-indexed column `score`)
    let target = 9_500;
    let seq_sql = format!("SELECT id, label FROM items WHERE score = {target};");
    let t_seq = Instant::now();
    let seq_out = db.execute(&seq_sql).unwrap();
    let seq_us = t_seq.elapsed().as_secs_f64() * 1_000_000.0;

    // 2. B+Tree Index Scan (indexed PRIMARY KEY `id`)
    let idx_sql = format!("SELECT id, label FROM items WHERE id = {target};");
    let t_idx = Instant::now();
    let idx_out = db.execute(&idx_sql).unwrap();
    let idx_us = t_idx.elapsed().as_secs_f64() * 1_000_000.0;

    if let (
        QueryOutput::Rows {
            plan_used: seq_plan,
            ..
        },
        QueryOutput::Rows {
            plan_used: idx_plan,
            ..
        },
    ) = (seq_out, idx_out)
    {
        println!("{seq_plan}: {seq_us:.1} us ({:.3} ms)", seq_us / 1000.0);
        println!("{idx_plan}: {idx_us:.1} us ({:.3} ms)", idx_us / 1000.0);
        println!("Speedup: {:.1}x faster with B+Tree IndexScan", seq_us / idx_us);
    }

    drop(db);
    let _ = std::fs::remove_file(path);
}
