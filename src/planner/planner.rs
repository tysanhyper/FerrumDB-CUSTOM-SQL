//! Rule-Based Query Planner: decides between `IndexScan` (B+Tree) and `SeqScan`.

use crate::catalog::schema::TableSchema;
use crate::executor::tuple::Value;
use crate::sql::ast::{CompareOp, Expr};
use crate::storage::page::PageId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanPlan {
    /// O(log N) point or range lookup via B+Tree index.
    IndexPointScan { root_page_id: PageId, key: i64 },
    /// O(log N + K) range lookup via B+Tree leaf chain.
    IndexRangeScan {
        root_page_id: PageId,
        start_key: i64,
        end_key: i64,
    },
    /// O(N) full scan over all heap pages of the table.
    SeqScan,
}

impl ScanPlan {
    pub fn label(&self) -> &'static str {
        match self {
            ScanPlan::IndexPointScan { .. } => "IndexScan (B+Tree Point)",
            ScanPlan::IndexRangeScan { .. } => "IndexScan (B+Tree Range)",
            ScanPlan::SeqScan => "SeqScan (Full Table)",
        }
    }
}

/// Choose the fastest physical scan plan for a query's `WHERE` expression.
pub fn choose_scan_plan(schema: &TableSchema, where_clause: Option<&Expr>) -> ScanPlan {
    let Some(Expr::Compare { column, op, value }) = where_clause else {
        return ScanPlan::SeqScan;
    };

    let Some((pk_col_idx, root_page_id)) = schema.pk_index else {
        return ScanPlan::SeqScan;
    };

    if schema.columns[pk_col_idx].name != *column {
        return ScanPlan::SeqScan;
    }

    let Value::Int(key) = *value else {
        return ScanPlan::SeqScan;
    };

    match op {
        CompareOp::Eq => ScanPlan::IndexPointScan { root_page_id, key },
        CompareOp::Gt => ScanPlan::IndexRangeScan {
            root_page_id,
            start_key: key.saturating_add(1),
            end_key: i64::MAX,
        },
        CompareOp::GtEq => ScanPlan::IndexRangeScan {
            root_page_id,
            start_key: key,
            end_key: i64::MAX,
        },
        CompareOp::Lt => ScanPlan::IndexRangeScan {
            root_page_id,
            start_key: i64::MIN,
            end_key: key.saturating_sub(1),
        },
        CompareOp::LtEq => ScanPlan::IndexRangeScan {
            root_page_id,
            start_key: i64::MIN,
            end_key: key,
        },
        CompareOp::NotEq => ScanPlan::SeqScan,
    }
}
