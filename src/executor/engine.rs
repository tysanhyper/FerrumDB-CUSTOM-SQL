//! Query Execution Engine (Volcano Iterator Model) & `Database` entrypoint.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::catalog::catalog::Catalog;
use crate::catalog::schema::TableSchema;
use crate::error::{DbError, Result};
use crate::executor::tuple::{Tuple, Value};
use crate::index::btree::{BPlusTree, RecordId};
use crate::planner::planner::{choose_scan_plan, ScanPlan};
use crate::sql::ast::{CompareOp, DataType, Expr, JoinClause, OrderBy, SelectColumns, Statement};
use crate::sql::parser::Parser;
use crate::storage::buffer_pool::BufferPoolManager;
use crate::storage::disk::DiskManager;
use crate::storage::page::PageId;
use crate::storage::wal::Wal;

const DEFAULT_POOL_SIZE: usize = 64;

/// Output returned by `Database::execute(sql)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryOutput {
    Message(String),
    Rows {
        columns: Vec<String>,
        rows: Vec<Vec<Value>>,
        plan_used: &'static str,
    },
}

/// Volcano-style row iterator (`next_row()` pulls one `(RecordId, Tuple)` at a time).
trait RowIterator {
    fn next_row(&mut self, bpm: &mut BufferPoolManager) -> Result<Option<(RecordId, Tuple)>>;
}

/// Sequential Scan over a table's heap pages.
struct SeqScanIter {
    heap_pages: Vec<PageId>,
    page_idx: usize,
    slot_id: u16,
    current_num_slots: Option<u16>,
}

impl SeqScanIter {
    fn new(heap_pages: Vec<PageId>) -> Self {
        Self {
            heap_pages,
            page_idx: 0,
            slot_id: 0,
            current_num_slots: None,
        }
    }
}

impl RowIterator for SeqScanIter {
    fn next_row(&mut self, bpm: &mut BufferPoolManager) -> Result<Option<(RecordId, Tuple)>> {
        while self.page_idx < self.heap_pages.len() {
            let pid = self.heap_pages[self.page_idx];
            let page = bpm.fetch_page(pid)?;

            let num_slots = match self.current_num_slots {
                Some(n) => n,
                None => {
                    let n = page.num_slots();
                    self.current_num_slots = Some(n);
                    n
                }
            };

            while self.slot_id < num_slots {
                let sid = self.slot_id;
                self.slot_id += 1;
                if let Some(raw) = page.get_tuple(sid)? {
                    let (tuple, _) = Tuple::from_bytes(raw)?;
                    bpm.unpin_page(pid, false)?;
                    return Ok(Some((
                        RecordId {
                            page_id: pid,
                            slot_id: sid,
                        },
                        tuple,
                    )));
                }
            }

            bpm.unpin_page(pid, false)?;
            self.page_idx += 1;
            self.slot_id = 0;
            self.current_num_slots = None;
        }
        Ok(None)
    }
}

/// Index Scan pulling matching `RecordId`s from a B+Tree and fetching only those rows.
struct IndexScanIter {
    rids: Vec<RecordId>,
    pos: usize,
}

impl IndexScanIter {
    fn new(rids: Vec<RecordId>) -> Self {
        Self { rids, pos: 0 }
    }
}

impl RowIterator for IndexScanIter {
    fn next_row(&mut self, bpm: &mut BufferPoolManager) -> Result<Option<(RecordId, Tuple)>> {
        while self.pos < self.rids.len() {
            let rid = self.rids[self.pos];
            self.pos += 1;

            let page = bpm.fetch_page(rid.page_id)?;
            let raw_opt = page.get_tuple(rid.slot_id)?.map(|s| s.to_vec());
            bpm.unpin_page(rid.page_id, false)?;

            if let Some(raw) = raw_opt {
                let (tuple, _) = Tuple::from_bytes(&raw)?;
                return Ok(Some((rid, tuple)));
            }
        }
        Ok(None)
    }
}

/// Filter operator wrapping any child `RowIterator`.
struct FilterIter {
    child: Box<dyn RowIterator>,
    schema: TableSchema,
    expr: Expr,
}

impl RowIterator for FilterIter {
    fn next_row(&mut self, bpm: &mut BufferPoolManager) -> Result<Option<(RecordId, Tuple)>> {
        while let Some((rid, tuple)) = self.child.next_row(bpm)? {
            if eval_expr(&self.expr, &self.schema, &tuple)? {
                return Ok(Some((rid, tuple)));
            }
        }
        Ok(None)
    }
}

pub struct Database {
    db_path: PathBuf,
    bpm: BufferPoolManager,
    catalog: Catalog,
    wal: Wal,
    in_tx: bool,
    tx_log: Vec<String>,
}

impl Database {
    fn undo_path_for(db_path: &Path) -> PathBuf {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(".undo");
        PathBuf::from(os)
    }

    /// Open or create a FerrumDB `.fdb` database file on disk, replaying any uncommitted WAL records.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path_ref = path.as_ref();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let undo_path = Self::undo_path_for(path_ref);
            // If a `.undo` snapshot exists on startup, a crash occurred mid-transaction before COMMIT.
            if undo_path.exists() {
                std::fs::rename(&undo_path, path_ref)?;
            }
        }

        let disk = DiskManager::open(path_ref)?;
        let mut bpm = BufferPoolManager::new(DEFAULT_POOL_SIZE, disk)?;
        let catalog = Catalog::load(&mut bpm)?;
        let mut wal = Wal::open(path_ref)?;
        let pending_wal = wal.read_records()?;

        let mut db = Self {
            db_path: path_ref.to_path_buf(),
            bpm,
            catalog,
            wal,
            in_tx: false,
            tx_log: Vec::new(),
        };
        if !pending_wal.is_empty() {
            for sql in pending_wal {
                // Replay idempotently without re-appending to WAL
                match db.execute_internal(&sql, false) {
                    Ok(_) => {}
                    Err(DbError::Execution(msg))
                        if msg.contains("already exists")
                            || msg.contains("Duplicate PRIMARY KEY") => {}
                    Err(e) => return Err(e),
                }
            }
            db.flush()?;
        }
        Ok(db)
    }

    /// Parse, plan, and execute a single SQL statement.
    pub fn execute(&mut self, sql: &str) -> Result<QueryOutput> {
        self.execute_internal(sql, true)
    }

    fn execute_internal(&mut self, sql: &str, log_wal: bool) -> Result<QueryOutput> {
        let stmt = Parser::parse_sql(sql)?;
        let is_dml_or_ddl = !matches!(
            stmt,
            Statement::Select { .. }
                | Statement::ShowTables
                | Statement::Begin
                | Statement::Commit
                | Statement::Rollback
        );

        if log_wal && is_dml_or_ddl {
            if self.in_tx {
                self.tx_log.push(sql.to_string());
            } else {
                self.wal.append(sql)?;
            }
        }

        match stmt {
            Statement::Begin => self.exec_begin(),
            Statement::Commit => self.exec_commit(),
            Statement::Rollback => self.exec_rollback(),
            Statement::ShowTables => self.exec_show_tables(),
            Statement::CreateTable { table, columns } => self.exec_create_table(table, columns),
            Statement::Insert { table, values } => self.exec_insert(table, values),
            Statement::Select {
                table,
                columns,
                join,
                where_clause,
                order_by,
                limit,
            } => self.exec_select(table, columns, join, where_clause, order_by, limit),
            Statement::Delete {
                table,
                where_clause,
            } => self.exec_delete(table, where_clause),
            Statement::Update {
                table,
                column,
                value,
                where_clause,
            } => self.exec_update(table, column, value, where_clause),
        }
    }

    fn exec_begin(&mut self) -> Result<QueryOutput> {
        if self.in_tx {
            return Err(DbError::Execution(
                "Transaction already in progress".into(),
            ));
        }
        self.flush()?;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let undo_path = Self::undo_path_for(&self.db_path);
            std::fs::copy(&self.db_path, &undo_path)?;
        }
        self.in_tx = true;
        self.tx_log.clear();
        Ok(QueryOutput::Message("Transaction started.".into()))
    }

    fn exec_commit(&mut self) -> Result<QueryOutput> {
        if !self.in_tx {
            return Err(DbError::Execution("No active transaction".into()));
        }
        let entries = std::mem::take(&mut self.tx_log);
        for sql in &entries {
            self.wal.append(sql)?;
        }
        self.in_tx = false;
        self.flush()?;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let undo_path = Self::undo_path_for(&self.db_path);
            if undo_path.exists() {
                let _ = std::fs::remove_file(undo_path);
            }
        }
        Ok(QueryOutput::Message("Transaction committed.".into()))
    }

    fn exec_rollback(&mut self) -> Result<QueryOutput> {
        if !self.in_tx {
            return Err(DbError::Execution("No active transaction".into()));
        }
        self.in_tx = false;
        self.tx_log.clear();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let undo_path = Self::undo_path_for(&self.db_path);
            if undo_path.exists() {
                std::fs::rename(&undo_path, &self.db_path)?;
            }
            let disk = DiskManager::open(&self.db_path)?;
            self.bpm = BufferPoolManager::new(DEFAULT_POOL_SIZE, disk)?;
            self.catalog = Catalog::load(&mut self.bpm)?;
            self.wal.truncate()?;
            return Ok(QueryOutput::Message("Transaction rolled back.".into()));
        }
        #[cfg(target_arch = "wasm32")]
        Err(DbError::Execution(
            "ROLLBACK requires native file-backed storage".into(),
        ))
    }

    fn exec_show_tables(&self) -> Result<QueryOutput> {
        let mut tables: Vec<&TableSchema> = self.catalog.tables.values().collect();
        tables.sort_by(|a, b| a.name.cmp(&b.name));

        let rows = tables
            .into_iter()
            .map(|t| {
                let cols: Vec<String> = t
                    .columns
                    .iter()
                    .map(|c| {
                        let pk = if c.is_primary_key { " PRIMARY KEY" } else { "" };
                        format!(
                            "{} {}{}",
                            c.name,
                            TableSchema::column_type_name(&c.data_type),
                            pk
                        )
                    })
                    .collect();
                let pk_col = match t.pk_index {
                    Some((idx, _)) => t.columns[idx].name.clone(),
                    None => "none".to_string(),
                };
                vec![
                    Value::Text(t.name.clone()),
                    Value::Text(cols.join(", ")),
                    Value::Int(t.heap_pages.len() as i64),
                    Value::Text(pk_col),
                ]
            })
            .collect();

        Ok(QueryOutput::Rows {
            columns: vec![
                "table_name".into(),
                "columns".into(),
                "heap_pages".into(),
                "indexed_pk".into(),
            ],
            rows,
            plan_used: "Catalog Lookup",
        })
    }

    pub fn list_tables(&self) -> Vec<&TableSchema> {
        self.catalog.tables.values().collect()
    }

    pub fn flush(&mut self) -> Result<()> {
        self.catalog.save(&mut self.bpm)?;
        self.bpm.flush_all()?;
        self.wal.truncate()?;
        Ok(())
    }

    fn exec_create_table(
        &mut self,
        table: String,
        columns: Vec<crate::sql::ast::ColumnDef>,
    ) -> Result<QueryOutput> {
        if self.catalog.tables.contains_key(&table) {
            return Err(DbError::Execution(format!(
                "Table '{table}' already exists"
            )));
        }
        if columns.is_empty() {
            return Err(DbError::Execution(
                "Table must have at least one column".into(),
            ));
        }

        let mut pk_index = None;
        for (idx, col) in columns.iter().enumerate() {
            if col.is_primary_key {
                if pk_index.is_some() {
                    return Err(DbError::Execution(
                        "Multiple PRIMARY KEY columns are not supported".into(),
                    ));
                }
                if col.data_type != DataType::Int {
                    return Err(DbError::Execution(
                        "PRIMARY KEY must be an INT column".into(),
                    ));
                }
                let tree = BPlusTree::create(&mut self.bpm)?;
                pk_index = Some((idx, tree.root_page_id));
            }
        }

        let first_heap_page = self.bpm.new_page()?;
        self.bpm.unpin_page(first_heap_page, true)?;

        let schema = TableSchema {
            name: table.clone(),
            columns,
            heap_pages: vec![first_heap_page],
            pk_index,
        };
        self.catalog.tables.insert(table.clone(), schema);
        self.flush()?;

        Ok(QueryOutput::Message(format!("Table '{table}' created.")))
    }

    fn exec_insert(&mut self, table: String, values: Vec<Value>) -> Result<QueryOutput> {
        let schema = self.catalog.get_table(&table)?.clone();
        if values.len() != schema.columns.len() {
            return Err(DbError::Execution(format!(
                "Expected {} values, got {}",
                schema.columns.len(),
                values.len()
            )));
        }

        // Validate column types
        for (col, val) in schema.columns.iter().zip(values.iter()) {
            validate_value_type(&col.name, &col.data_type, val)?;
        }

        // Enforce primary key uniqueness if indexed
        if let Some((pk_col_idx, root_pid)) = schema.pk_index {
            if let Value::Int(pk_val) = values[pk_col_idx] {
                let tree = BPlusTree::open(root_pid);
                if let Some(existing_rid) = tree.search(&mut self.bpm, pk_val)? {
                    if self.is_rid_alive(existing_rid)? {
                        return Err(DbError::Execution(format!(
                            "Duplicate PRIMARY KEY value: {pk_val}"
                        )));
                    }
                }
            }
        }

        self.insert_row_into_table(&table, &schema, values)?;
        Ok(QueryOutput::Message("1 row inserted.".into()))
    }

    fn insert_row_into_table(
        &mut self,
        table: &str,
        schema: &TableSchema,
        values: Vec<Value>,
    ) -> Result<()> {
        let tuple_bytes = Tuple::new(values.clone()).to_bytes()?;

        let last_pid = *schema
            .heap_pages
            .last()
            .ok_or_else(|| DbError::Storage("Table has no heap pages".into()))?;

        let slot_opt = {
            let page = self.bpm.fetch_page_mut(last_pid)?;
            page.insert_tuple(&tuple_bytes)?
        };
        self.bpm.unpin_page(last_pid, slot_opt.is_some())?;

        let rid = if let Some(slot_id) = slot_opt {
            RecordId {
                page_id: last_pid,
                slot_id,
            }
        } else {
            let new_pid = self.bpm.new_page()?;
            let new_slot = {
                let page = self.bpm.fetch_page_mut(new_pid)?;
                page.insert_tuple(&tuple_bytes)?.ok_or_else(|| {
                    DbError::Storage("Tuple too large to fit in a 4 KB page".into())
                })?
            };
            self.bpm.unpin_page(new_pid, true)?; // unpin fetch_page_mut
            self.bpm.unpin_page(new_pid, true)?; // unpin new_page
            self.catalog
                .get_table_mut(table)?
                .heap_pages
                .push(new_pid);
            self.catalog.save(&mut self.bpm)?;
            RecordId {
                page_id: new_pid,
                slot_id: new_slot,
            }
        };

        if let Some((pk_col_idx, root_pid)) = schema.pk_index {
            if let Value::Int(pk_val) = values[pk_col_idx] {
                let mut tree = BPlusTree::open(root_pid);
                tree.insert(&mut self.bpm, pk_val, rid)?;
                if tree.root_page_id != root_pid {
                    self.catalog.get_table_mut(table)?.pk_index =
                        Some((pk_col_idx, tree.root_page_id));
                    self.catalog.save(&mut self.bpm)?;
                }
            }
        }

        Ok(())
    }

    fn exec_select(
        &mut self,
        table: String,
        columns: SelectColumns,
        join: Option<JoinClause>,
        where_clause: Option<Expr>,
        order_by: Option<OrderBy>,
        limit: Option<usize>,
    ) -> Result<QueryOutput> {
        if let Some(jc) = join {
            return self.exec_hash_join(&table, columns, jc, where_clause, order_by, limit);
        }

        let schema = self.catalog.get_table(&table)?.clone();
        let plan = choose_scan_plan(&schema, where_clause.as_ref());
        let plan_used = plan.label();

        let mut iter = self.build_scan_iterator(&schema, &plan, where_clause.as_ref())?;
        let mut matched_tuples = Vec::new();
        while let Some((_, tuple)) = iter.next_row(&mut self.bpm)? {
            matched_tuples.push(tuple);
        }

        // Optional ORDER BY
        if let Some(ob) = order_by {
            let col_idx = schema.column_index(&ob.column).ok_or_else(|| {
                DbError::Execution(format!("Unknown column in ORDER BY: '{}'", ob.column))
            })?;
            matched_tuples.sort_by(|a, b| {
                let ord = compare_values(&a.values[col_idx], &b.values[col_idx])
                    .unwrap_or(Ordering::Equal);
                if ob.descending {
                    ord.reverse()
                } else {
                    ord
                }
            });
        }

        // Optional LIMIT
        if let Some(n) = limit {
            matched_tuples.truncate(n);
        }

        // Projection
        let (out_cols, col_indices): (Vec<String>, Vec<usize>) = match columns {
            SelectColumns::All => (
                schema.columns.iter().map(|c| c.name.clone()).collect(),
                (0..schema.columns.len()).collect(),
            ),
            SelectColumns::Named(names) => {
                let mut idxs = Vec::with_capacity(names.len());
                for name in &names {
                    let idx = schema.column_index(name).ok_or_else(|| {
                        DbError::Execution(format!("Unknown column '{name}' in table '{table}'"))
                    })?;
                    idxs.push(idx);
                }
                (names, idxs)
            }
        };

        let rows = matched_tuples
            .into_iter()
            .map(|t| col_indices.iter().map(|&i| t.values[i].clone()).collect())
            .collect();

        Ok(QueryOutput::Rows {
            columns: out_cols,
            rows,
            plan_used,
        })
    }

    /// O(N + M) Hash Join for `INNER JOIN`:
    /// 1. Build phase: hash right table rows into a `HashMap<JoinKey, Vec<Tuple>>`.
    /// 2. Probe phase: stream left table rows and emit matching combined tuples.
    fn exec_hash_join(
        &mut self,
        left_table: &str,
        columns: SelectColumns,
        jc: JoinClause,
        where_clause: Option<Expr>,
        order_by: Option<OrderBy>,
        limit: Option<usize>,
    ) -> Result<QueryOutput> {
        let left_schema = self.catalog.get_table(left_table)?.clone();
        let right_schema = self.catalog.get_table(&jc.table)?.clone();

        let left_key_idx = resolve_single_table_col(&left_schema, &jc.left_col)?;
        let right_key_idx = resolve_single_table_col(&right_schema, &jc.right_col)?;

        // Build phase: scan right table into HashMap
        let mut right_iter = SeqScanIter::new(right_schema.heap_pages.clone());
        let mut hash_table: HashMap<Value, Vec<Tuple>> = HashMap::new();
        while let Some((_, r_tuple)) = right_iter.next_row(&mut self.bpm)? {
            let key = r_tuple.values[right_key_idx].clone();
            hash_table.entry(key).or_default().push(r_tuple);
        }

        // Probe phase: stream left table and combine matching pairs
        let mut left_iter = SeqScanIter::new(left_schema.heap_pages.clone());
        let mut joined_tuples = Vec::new();
        while let Some((_, l_tuple)) = left_iter.next_row(&mut self.bpm)? {
            let key = &l_tuple.values[left_key_idx];
            if let Some(matches) = hash_table.get(key) {
                for r_tuple in matches {
                    let mut combined = l_tuple.values.clone();
                    combined.extend(r_tuple.values.iter().cloned());
                    joined_tuples.push(Tuple::new(combined));
                }
            }
        }

        // Combined qualified column names (e.g., "users.id", "orders.amount")
        let mut qualified_cols: Vec<String> = left_schema
            .columns
            .iter()
            .map(|c| format!("{left_table}.{}", c.name))
            .collect();
        qualified_cols.extend(
            right_schema
                .columns
                .iter()
                .map(|c| format!("{}.{}", jc.table, c.name)),
        );

        // Optional WHERE filter on joined rows
        if let Some(expr) = where_clause {
            let mut filtered = Vec::with_capacity(joined_tuples.len());
            for t in joined_tuples {
                if eval_expr_with_resolver(&expr, &t, |name| {
                    resolve_joined_col(&qualified_cols, name)
                })? {
                    filtered.push(t);
                }
            }
            joined_tuples = filtered;
        }

        // Optional ORDER BY
        if let Some(ob) = order_by {
            let col_idx = resolve_joined_col(&qualified_cols, &ob.column)?;
            joined_tuples.sort_by(|a, b| {
                let ord = compare_values(&a.values[col_idx], &b.values[col_idx])
                    .unwrap_or(Ordering::Equal);
                if ob.descending {
                    ord.reverse()
                } else {
                    ord
                }
            });
        }

        // Optional LIMIT
        if let Some(n) = limit {
            joined_tuples.truncate(n);
        }

        // Projection
        let (out_cols, col_indices): (Vec<String>, Vec<usize>) = match columns {
            SelectColumns::All => (qualified_cols.clone(), (0..qualified_cols.len()).collect()),
            SelectColumns::Named(names) => {
                let mut idxs = Vec::with_capacity(names.len());
                for name in &names {
                    idxs.push(resolve_joined_col(&qualified_cols, name)?);
                }
                (names, idxs)
            }
        };

        let rows = joined_tuples
            .into_iter()
            .map(|t| col_indices.iter().map(|&i| t.values[i].clone()).collect())
            .collect();

        Ok(QueryOutput::Rows {
            columns: out_cols,
            rows,
            plan_used: "HashJoin (Inner)",
        })
    }

    fn exec_delete(&mut self, table: String, where_clause: Option<Expr>) -> Result<QueryOutput> {
        let schema = self.catalog.get_table(&table)?.clone();
        let plan = choose_scan_plan(&schema, where_clause.as_ref());
        let mut iter = self.build_scan_iterator(&schema, &plan, where_clause.as_ref())?;

        let mut to_delete = Vec::new();
        while let Some((rid, _)) = iter.next_row(&mut self.bpm)? {
            to_delete.push(rid);
        }

        let mut deleted = 0usize;
        for rid in to_delete {
            let page = self.bpm.fetch_page_mut(rid.page_id)?;
            if page.delete_tuple(rid.slot_id)? {
                deleted += 1;
            }
            self.bpm.unpin_page(rid.page_id, true)?;
        }

        Ok(QueryOutput::Message(format!("{deleted} row(s) deleted.")))
    }

    fn exec_update(
        &mut self,
        table: String,
        column: String,
        value: Value,
        where_clause: Option<Expr>,
    ) -> Result<QueryOutput> {
        let schema = self.catalog.get_table(&table)?.clone();
        let col_idx = schema
            .column_index(&column)
            .ok_or_else(|| DbError::Execution(format!("Unknown column '{column}' in '{table}'")))?;
        validate_value_type(&column, &schema.columns[col_idx].data_type, &value)?;

        let plan = choose_scan_plan(&schema, where_clause.as_ref());
        let mut iter = self.build_scan_iterator(&schema, &plan, where_clause.as_ref())?;

        let mut matches = Vec::new();
        while let Some((rid, tuple)) = iter.next_row(&mut self.bpm)? {
            matches.push((rid, tuple));
        }

        if let Some((pk_col_idx, root_pid)) = schema.pk_index {
            if col_idx == pk_col_idx && matches.len() > 1 {
                return Err(DbError::Execution(
                    "Cannot update PRIMARY KEY across multiple rows".into(),
                ));
            }
            if col_idx == pk_col_idx && matches.len() == 1 {
                if let Value::Int(new_pk) = value {
                    if matches[0].1.values[pk_col_idx] != value {
                        let tree = BPlusTree::open(root_pid);
                        if let Some(existing_rid) = tree.search(&mut self.bpm, new_pk)? {
                            if self.is_rid_alive(existing_rid)? {
                                return Err(DbError::Execution(format!(
                                    "Duplicate PRIMARY KEY value: {new_pk}"
                                )));
                            }
                        }
                    }
                }
            }
        }

        let updated = matches.len();
        for (old_rid, mut tuple) in matches {
            let page = self.bpm.fetch_page_mut(old_rid.page_id)?;
            page.delete_tuple(old_rid.slot_id)?;
            self.bpm.unpin_page(old_rid.page_id, true)?;

            tuple.values[col_idx] = value.clone();
            let current_schema = self.catalog.get_table(&table)?.clone();
            self.insert_row_into_table(&table, &current_schema, tuple.values)?;
        }

        Ok(QueryOutput::Message(format!("{updated} row(s) updated.")))
    }

    fn is_rid_alive(&mut self, rid: RecordId) -> Result<bool> {
        let page = self.bpm.fetch_page(rid.page_id)?;
        let alive = page.get_tuple(rid.slot_id)?.is_some();
        self.bpm.unpin_page(rid.page_id, false)?;
        Ok(alive)
    }

    fn build_scan_iterator(
        &mut self,
        schema: &TableSchema,
        plan: &ScanPlan,
        where_clause: Option<&Expr>,
    ) -> Result<Box<dyn RowIterator>> {
        match plan {
            ScanPlan::IndexPointScan { root_page_id, key } => {
                let tree = BPlusTree::open(*root_page_id);
                let rids = match tree.search(&mut self.bpm, *key)? {
                    Some(rid) => vec![rid],
                    None => Vec::new(),
                };
                Ok(Box::new(IndexScanIter::new(rids)))
            }
            ScanPlan::IndexRangeScan {
                root_page_id,
                start_key,
                end_key,
            } => {
                let tree = BPlusTree::open(*root_page_id);
                let pairs = tree.range_scan(&mut self.bpm, *start_key, *end_key)?;
                let rids = pairs.into_iter().map(|(_, rid)| rid).collect();
                Ok(Box::new(IndexScanIter::new(rids)))
            }
            ScanPlan::SeqScan => {
                let base: Box<dyn RowIterator> = Box::new(SeqScanIter::new(schema.heap_pages.clone()));
                if let Some(expr) = where_clause {
                    Ok(Box::new(FilterIter {
                        child: base,
                        schema: schema.clone(),
                        expr: expr.clone(),
                    }))
                } else {
                    Ok(base)
                }
            }
        }
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if !self.in_tx {
            let _ = self.flush();
        }
    }
}

fn validate_value_type(col_name: &str, expected: &DataType, val: &Value) -> Result<()> {
    let matches = matches!(
        (expected, val),
        (DataType::Int, Value::Int(_))
            | (DataType::Text, Value::Text(_))
            | (DataType::Bool, Value::Bool(_))
    );
    if !matches {
        return Err(DbError::Execution(format!(
            "Type mismatch for column '{col_name}': expected {expected:?}"
        )));
    }
    Ok(())
}

fn compare_values(a: &Value, b: &Value) -> Result<Ordering> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Ok(x.cmp(y)),
        (Value::Text(x), Value::Text(y)) => Ok(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Ok(x.cmp(y)),
        _ => Err(DbError::Execution(
            "Cannot compare values of different types".into(),
        )),
    }
}

fn resolve_single_table_col(schema: &TableSchema, name: &str) -> Result<usize> {
    let bare = name
        .strip_prefix(&format!("{}.", schema.name))
        .unwrap_or(name);
    schema.column_index(bare).ok_or_else(|| {
        DbError::Execution(format!("Unknown column '{name}' in table '{}'", schema.name))
    })
}

fn resolve_joined_col(qualified_cols: &[String], name: &str) -> Result<usize> {
    if let Some(idx) = qualified_cols.iter().position(|q| q == name) {
        return Ok(idx);
    }
    let suffix = format!(".{name}");
    let matches: Vec<usize> = qualified_cols
        .iter()
        .enumerate()
        .filter(|(_, q)| q.ends_with(&suffix))
        .map(|(i, _)| i)
        .collect();
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(DbError::Execution(format!("Unknown column '{name}'"))),
        _ => Err(DbError::Execution(format!(
            "Ambiguous column '{name}' — qualify it as table.{name}"
        ))),
    }
}

fn eval_expr(expr: &Expr, schema: &TableSchema, tuple: &Tuple) -> Result<bool> {
    eval_expr_with_resolver(expr, tuple, |col| {
        schema
            .column_index(col)
            .ok_or_else(|| DbError::Execution(format!("Unknown column in WHERE: '{col}'")))
    })
}

fn eval_expr_with_resolver<F>(expr: &Expr, tuple: &Tuple, resolve: F) -> Result<bool>
where
    F: Fn(&str) -> Result<usize> + Copy,
{
    match expr {
        Expr::Compare { column, op, value } => {
            let col_idx = resolve(column)?;
            eval_compare(&tuple.values[col_idx], op, value)
        }
        Expr::And(left, right) => {
            Ok(eval_expr_with_resolver(left, tuple, resolve)?
                && eval_expr_with_resolver(right, tuple, resolve)?)
        }
        Expr::Or(left, right) => {
            Ok(eval_expr_with_resolver(left, tuple, resolve)?
                || eval_expr_with_resolver(right, tuple, resolve)?)
        }
    }
}

fn eval_compare(a: &Value, op: &CompareOp, b: &Value) -> Result<bool> {
    let ord = compare_values(a, b)?;
    Ok(match op {
        CompareOp::Eq => ord == Ordering::Equal,
        CompareOp::NotEq => ord != Ordering::Equal,
        CompareOp::Lt => ord == Ordering::Less,
        CompareOp::LtEq => ord != Ordering::Greater,
        CompareOp::Gt => ord == Ordering::Greater,
        CompareOp::GtEq => ord != Ordering::Less,
    })
}
