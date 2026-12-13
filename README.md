# FerrumDB

A disk-backed, B+Tree-indexed relational SQL database engine built from scratch in Rust using only the standard library (`std`).

**[Live WebAssembly SQL Playground → https://ferrum-db.vercel.app/](https://ferrum-db.vercel.app/)**

## Architecture

```text
+-------------------------------------------------------------------+
|  SQL Frontend       Lexer -> Recursive-Descent Parser -> AST      |
+-------------------------------------------------------------------+
|  Planner & Catalog  Rule-based Optimizer (SeqScan vs IndexScan)   |
+-------------------------------------------------------------------+
|  Execution Engine   Volcano Iterator Model & Tuple Serialization  |
+-------------------------------------------------------------------+
|  Index Layer        Disk-backed B+Tree (point & range scans)      |
+-------------------------------------------------------------------+
|  Buffer Pool        Fixed-frame RAM Cache with LRU Eviction       |
+-------------------------------------------------------------------+
|  Storage Engine     4 KB Slotted Pages & DiskManager (Magic Header)|
+-------------------------------------------------------------------+
```

## Implemented Components

- **Tuple Serialization (`src/executor/tuple.rs`)**: Compact little-endian binary encoding for `INT` (`i64`), `TEXT` (length-prefixed UTF-8), and `BOOL` values with bounds-checked deserialization.
- **4 KB Slotted Pages (`src/storage/page.rs`)**: Variable-length row storage inside fixed 4,096-byte pages (`SlotId` directory growing forward, tuple payloads growing backward) with tombstone deletes.
- **Disk Manager (`src/storage/disk.rs`)**: Page-aligned file I/O with a Page 0 header enforcing `FERRUMDB` magic bytes and format versioning.
- **Buffer Pool Manager (`src/storage/buffer_pool.rs`)**: In-memory page frame cache with `pin_count` tracking, dirty-page writeback, and LRU eviction.
- **B+Tree Index (`src/index/btree.rs`)**: Disk-backed B+Tree stored in 4 KB pages supporting $O(\log N)$ point lookups, linked-leaf range scans, and automatic leaf/internal/root node splits.
- **SQL Frontend (`src/sql/`)**: Hand-written Lexer, AST, and Recursive-Descent Parser supporting `CREATE TABLE`, `INSERT`, `SELECT` (`WHERE`, `ORDER BY`, `LIMIT`), `UPDATE`, and `DELETE`.
- **Catalog, Planner & Volcano Executor (`src/catalog/`, `src/planner/`, `src/executor/engine.rs`)**: Persisted table/index metadata, rule-based `IndexScan` vs `SeqScan` selection, $O(N+M)$ Hash Join, and pull-based row iterators.
- **Write-Ahead Log (`src/storage/wal.rs`)**: Checksummed append-only WAL (`<db>.wal`) with `fsync` durability and automatic crash recovery on startup.

## Benchmark (`cargo run --release --example bench`)

10,000-row table (`id INT PRIMARY KEY, score INT, label TEXT`):
- **Bulk Insert (with B+Tree indexing)**: `27.60 ms`
- **SeqScan (`WHERE score = 9500`)**: `1,239.1 µs` (`1.239 ms`)
- **B+Tree IndexScan (`WHERE id = 9500`)**: `5.4 µs` (`0.005 ms`) — **231.0x speedup**

## Getting Started

### Prerequisites
- Rust 1.75+ (`cargo` and `rustc`)

### Run Tests (Unit + End-to-End Persistence)
```bash
cargo test
```

### Run Interactive SQL Shell (Native CLI)
```bash
cargo run -- my_database.fdb
```

### Run WebAssembly SQL Playground (Vercel-Ready)
```bash
cargo build --lib --target wasm32-unknown-unknown --release
cp target/wasm32-unknown-unknown/release/ferrumdb.wasm web/ferrumdb.wasm
python3 -m http.server 8080 --directory web
```
Deploy directly to **Vercel** (configured via `vercel.json` to serve `web/` with `application/wasm` headers).

Example session:
```sql
ferrumdb> CREATE TABLE users (id INT PRIMARY KEY, name TEXT, active BOOL);
Table 'users' created. (0.05 ms)
ferrumdb> INSERT INTO users VALUES (1, 'Alice', true);
1 row inserted. (0.03 ms)
ferrumdb> SELECT * FROM users WHERE id = 1;
+----+-------+--------+
| id | name  | active |
+----+-------+--------+
| 1  | Alice | true   |
+----+-------+--------+
1 row(s) | Plan: IndexScan (B+Tree Point) | 0.04 ms
```

## Roadmap
- [x] Binary tuple serialization
- [x] 4 KB slotted pages & `DiskManager` with magic header validation
- [x] LRU `BufferPoolManager` with page pinning and dirty writeback
- [x] Disk-backed B+Tree index with node splitting & range scans
- [x] SQL Lexer, AST & Recursive-Descent Parser
- [x] System Catalog, Rule-based Planner (`SeqScan` vs `IndexScan`), Volcano Executor & Interactive REPL
- [x] `UPDATE` support & 10k-row `SeqScan` vs `B+Tree IndexScan` benchmark
- [x] `INNER JOIN` (`O(N+M)` Hash Join) & `AND`/`OR` boolean expressions
- [x] Write-Ahead Log (WAL) with FNV-1a checksums & crash recovery
- [x] Atomic transactions (`BEGIN`, `COMMIT`, `ROLLBACK`) with undo snapshot recovery
