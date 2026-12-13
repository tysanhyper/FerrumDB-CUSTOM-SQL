//! Table and column metadata definitions.

use crate::sql::ast::{ColumnDef, DataType};
use crate::storage::page::PageId;

#[derive(Debug, Clone)]
pub struct TableSchema {
    pub name: String,
    pub columns: Vec<ColumnDef>,
    /// Ordered list of heap pages holding this table's rows.
    pub heap_pages: Vec<PageId>,
    /// Optional primary key B+Tree index: `(pk_column_index, btree_root_page_id)`.
    pub pk_index: Option<(usize, PageId)>,
}

impl TableSchema {
    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }

    pub fn column_type_name(dt: &DataType) -> &'static str {
        match dt {
            DataType::Int => "INT",
            DataType::Text => "TEXT",
            DataType::Bool => "BOOL",
        }
    }
}
