//! Abstract Syntax Tree (AST): structured representation of parsed SQL statements.

use crate::executor::tuple::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataType {
    Int,
    Text,
    Bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDef {
    pub name: String,
    pub data_type: DataType,
    pub is_primary_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompareOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    Compare {
        column: String,
        op: CompareOp,
        value: Value,
    },
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderBy {
    pub column: String,
    pub descending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectColumns {
    All,
    Named(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinClause {
    pub table: String,
    pub left_col: String,
    pub right_col: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    CreateTable {
        table: String,
        columns: Vec<ColumnDef>,
    },
    Insert {
        table: String,
        values: Vec<Value>,
    },
    Select {
        table: String,
        columns: SelectColumns,
        join: Option<JoinClause>,
        where_clause: Option<Expr>,
        order_by: Option<OrderBy>,
        limit: Option<usize>,
    },
    Delete {
        table: String,
        where_clause: Option<Expr>,
    },
    Update {
        table: String,
        column: String,
        value: Value,
        where_clause: Option<Expr>,
    },
    Begin,
    Commit,
    Rollback,
    ShowTables,
}
