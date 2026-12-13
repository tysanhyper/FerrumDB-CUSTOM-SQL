//! Recursive-Descent SQL Parser: turns a `Vec<Token>` into a `Statement` AST.

use crate::error::{DbError, Result};
use crate::executor::tuple::Value;
use crate::sql::ast::{
    ColumnDef, CompareOp, DataType, Expr, JoinClause, OrderBy, SelectColumns, Statement,
};
use crate::sql::lexer::{tokenize, Token};

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    pub fn parse_sql(sql: &str) -> Result<Statement> {
        let tokens = tokenize(sql)?;
        if tokens.is_empty() {
            return Err(DbError::Syntax("Empty SQL statement".into()));
        }
        let mut parser = Self { tokens, pos: 0 };
        let stmt = parser.parse_statement()?;
        // Optional trailing semicolon
        parser.consume_if(&Token::Semicolon);
        if parser.pos < parser.tokens.len() {
            return Err(DbError::Syntax(format!(
                "Unexpected trailing token: {:?}",
                parser.tokens[parser.pos]
            )));
        }
        Ok(stmt)
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn advance(&mut self) -> Result<Token> {
        if self.pos >= self.tokens.len() {
            return Err(DbError::Syntax("Unexpected end of SQL input".into()));
        }
        let tok = self.tokens[self.pos].clone();
        self.pos += 1;
        Ok(tok)
    }

    fn consume_if(&mut self, expected: &Token) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: &Token) -> Result<()> {
        let tok = self.advance()?;
        if &tok != expected {
            return Err(DbError::Syntax(format!(
                "Expected {expected:?}, found {tok:?}"
            )));
        }
        Ok(())
    }

    fn expect_ident(&mut self) -> Result<String> {
        match self.advance()? {
            Token::Ident(name) => Ok(name),
            other => Err(DbError::Syntax(format!(
                "Expected identifier, found {other:?}"
            ))),
        }
    }

    fn expect_col_ref(&mut self) -> Result<String> {
        let first = self.expect_ident()?;
        if self.consume_if(&Token::Dot) {
            let second = self.expect_ident()?;
            Ok(format!("{first}.{second}"))
        } else {
            Ok(first)
        }
    }

    fn parse_statement(&mut self) -> Result<Statement> {
        match self.peek() {
            Some(Token::Create) => self.parse_create_table(),
            Some(Token::Insert) => self.parse_insert(),
            Some(Token::Select) => self.parse_select(),
            Some(Token::Update) => self.parse_update(),
            Some(Token::Delete) => self.parse_delete(),
            Some(Token::Begin) => {
                self.advance()?;
                Ok(Statement::Begin)
            }
            Some(Token::Commit) => {
                self.advance()?;
                Ok(Statement::Commit)
            }
            Some(Token::Rollback) => {
                self.advance()?;
                Ok(Statement::Rollback)
            }
            Some(Token::Show) => {
                self.advance()?;
                self.expect(&Token::Tables)?;
                Ok(Statement::ShowTables)
            }
            Some(other) => Err(DbError::Syntax(format!(
                "Unexpected start of statement: {other:?}"
            ))),
            None => Err(DbError::Syntax("Empty SQL statement".into())),
        }
    }

    fn parse_create_table(&mut self) -> Result<Statement> {
        self.expect(&Token::Create)?;
        self.expect(&Token::Table)?;
        let table = self.expect_ident()?;
        self.expect(&Token::LParen)?;

        let mut columns = Vec::new();
        loop {
            let name = self.expect_ident()?;
            let data_type = match self.advance()? {
                Token::IntType => DataType::Int,
                Token::TextType => DataType::Text,
                Token::BoolType => DataType::Bool,
                other => {
                    return Err(DbError::Syntax(format!(
                        "Expected column type (INT, TEXT, BOOL), found {other:?}"
                    )))
                }
            };
            let is_primary_key = if self.consume_if(&Token::Primary) {
                self.expect(&Token::Key)?;
                true
            } else {
                false
            };

            columns.push(ColumnDef {
                name,
                data_type,
                is_primary_key,
            });

            if !self.consume_if(&Token::Comma) {
                break;
            }
        }

        self.expect(&Token::RParen)?;
        Ok(Statement::CreateTable { table, columns })
    }

    fn parse_insert(&mut self) -> Result<Statement> {
        self.expect(&Token::Insert)?;
        self.expect(&Token::Into)?;
        let table = self.expect_ident()?;
        self.expect(&Token::Values)?;
        self.expect(&Token::LParen)?;

        let mut values = Vec::new();
        loop {
            values.push(self.parse_literal()?);
            if !self.consume_if(&Token::Comma) {
                break;
            }
        }
        self.expect(&Token::RParen)?;

        Ok(Statement::Insert { table, values })
    }

    fn parse_select(&mut self) -> Result<Statement> {
        self.expect(&Token::Select)?;

        let columns = if self.consume_if(&Token::Star) {
            SelectColumns::All
        } else {
            let mut cols = Vec::new();
            loop {
                cols.push(self.expect_col_ref()?);
                if !self.consume_if(&Token::Comma) {
                    break;
                }
            }
            SelectColumns::Named(cols)
        };

        self.expect(&Token::From)?;
        let table = self.expect_ident()?;

        let join = if self.consume_if(&Token::Inner) {
            self.expect(&Token::Join)?;
            let join_table = self.expect_ident()?;
            self.expect(&Token::On)?;
            let left_col = self.expect_col_ref()?;
            self.expect(&Token::Eq)?;
            let right_col = self.expect_col_ref()?;
            Some(JoinClause {
                table: join_table,
                left_col,
                right_col,
            })
        } else {
            None
        };

        let where_clause = if self.consume_if(&Token::Where) {
            Some(self.parse_where()?)
        } else {
            None
        };

        let order_by = if self.consume_if(&Token::Order) {
            self.expect(&Token::By)?;
            let column = self.expect_col_ref()?;
            let descending = if self.consume_if(&Token::Desc) {
                true
            } else {
                self.consume_if(&Token::Asc);
                false
            };
            Some(OrderBy { column, descending })
        } else {
            None
        };

        let limit = if self.consume_if(&Token::Limit) {
            match self.advance()? {
                Token::Number(n) if n >= 0 => Some(n as usize),
                other => {
                    return Err(DbError::Syntax(format!(
                        "Expected non-negative LIMIT integer, found {other:?}"
                    )))
                }
            }
        } else {
            None
        };

        Ok(Statement::Select {
            table,
            columns,
            join,
            where_clause,
            order_by,
            limit,
        })
    }

    fn parse_delete(&mut self) -> Result<Statement> {
        self.expect(&Token::Delete)?;
        self.expect(&Token::From)?;
        let table = self.expect_ident()?;

        let where_clause = if self.consume_if(&Token::Where) {
            Some(self.parse_where()?)
        } else {
            None
        };

        Ok(Statement::Delete {
            table,
            where_clause,
        })
    }

    fn parse_update(&mut self) -> Result<Statement> {
        self.expect(&Token::Update)?;
        let table = self.expect_ident()?;
        self.expect(&Token::Set)?;
        let column = self.expect_col_ref()?;
        self.expect(&Token::Eq)?;
        let value = self.parse_literal()?;

        let where_clause = if self.consume_if(&Token::Where) {
            Some(self.parse_where()?)
        } else {
            None
        };

        Ok(Statement::Update {
            table,
            column,
            value,
            where_clause,
        })
    }

    fn parse_where(&mut self) -> Result<Expr> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr> {
        let mut left = self.parse_and()?;
        while self.consume_if(&Token::Or) {
            let right = self.parse_and()?;
            left = Expr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr> {
        let mut left = self.parse_primary_expr()?;
        while self.consume_if(&Token::And) {
            let right = self.parse_primary_expr()?;
            left = Expr::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_primary_expr(&mut self) -> Result<Expr> {
        if self.consume_if(&Token::LParen) {
            let inner = self.parse_or()?;
            self.expect(&Token::RParen)?;
            return Ok(inner);
        }

        let column = self.expect_col_ref()?;
        let op = match self.advance()? {
            Token::Eq => CompareOp::Eq,
            Token::NotEq => CompareOp::NotEq,
            Token::Lt => CompareOp::Lt,
            Token::LtEq => CompareOp::LtEq,
            Token::Gt => CompareOp::Gt,
            Token::GtEq => CompareOp::GtEq,
            other => {
                return Err(DbError::Syntax(format!(
                    "Expected comparison operator, found {other:?}"
                )))
            }
        };
        let value = self.parse_literal()?;
        Ok(Expr::Compare { column, op, value })
    }

    fn parse_literal(&mut self) -> Result<Value> {
        match self.advance()? {
            Token::Number(n) => Ok(Value::Int(n)),
            Token::StringLit(s) => Ok(Value::Text(s)),
            Token::True => Ok(Value::Bool(true)),
            Token::False => Ok(Value::Bool(false)),
            other => Err(DbError::Syntax(format!(
                "Expected literal value, found {other:?}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_create_table() {
        let stmt =
            Parser::parse_sql("CREATE TABLE users (id INT PRIMARY KEY, name TEXT, active BOOL);")
                .unwrap();
        assert_eq!(
            stmt,
            Statement::CreateTable {
                table: "users".into(),
                columns: vec![
                    ColumnDef {
                        name: "id".into(),
                        data_type: DataType::Int,
                        is_primary_key: true
                    },
                    ColumnDef {
                        name: "name".into(),
                        data_type: DataType::Text,
                        is_primary_key: false
                    },
                    ColumnDef {
                        name: "active".into(),
                        data_type: DataType::Bool,
                        is_primary_key: false
                    },
                ],
            }
        );
    }

    #[test]
    fn parses_select_with_where_order_limit() {
        let stmt = Parser::parse_sql(
            "SELECT name FROM users WHERE id >= 5 ORDER BY id DESC LIMIT 10;",
        )
        .unwrap();
        assert_eq!(
            stmt,
            Statement::Select {
                table: "users".into(),
                columns: SelectColumns::Named(vec!["name".into()]),
                join: None,
                where_clause: Some(Expr::Compare {
                    column: "id".into(),
                    op: CompareOp::GtEq,
                    value: Value::Int(5),
                }),
                order_by: Some(OrderBy {
                    column: "id".into(),
                    descending: true
                }),
                limit: Some(10),
            }
        );
    }

    #[test]
    fn rejects_broken_sql() {
        assert!(Parser::parse_sql("SELECT FROM users;").is_err());
    }
}
