//! SQL Lexer (Tokenizer): turns raw SQL text into a stream of `Token`s.

use crate::error::{DbError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    // Keywords
    Create,
    Table,
    Insert,
    Into,
    Values,
    Select,
    From,
    Inner,
    Join,
    On,
    Where,
    And,
    Or,
    Update,
    Set,
    Delete,
    Begin,
    Commit,
    Rollback,
    Show,
    Tables,
    Order,
    By,
    Asc,
    Desc,
    Limit,
    Primary,
    Key,
    IntType,
    TextType,
    BoolType,
    True,
    False,

    // Identifiers & Literals
    Ident(String),
    Number(i64),
    StringLit(String),

    // Punctuation & Operators
    LParen,
    RParen,
    Comma,
    Dot,
    Semicolon,
    Star,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

pub fn tokenize(input: &str) -> Result<Vec<Token>> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];

        // Skip whitespace
        if ch.is_whitespace() {
            i += 1;
            continue;
        }

        // Single-character punctuation
        match ch {
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
                continue;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
                continue;
            }
            ',' => {
                tokens.push(Token::Comma);
                i += 1;
                continue;
            }
            '.' => {
                tokens.push(Token::Dot);
                i += 1;
                continue;
            }
            ';' => {
                tokens.push(Token::Semicolon);
                i += 1;
                continue;
            }
            '*' => {
                tokens.push(Token::Star);
                i += 1;
                continue;
            }
            '=' => {
                tokens.push(Token::Eq);
                i += 1;
                continue;
            }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::LtEq);
                    i += 2;
                } else {
                    tokens.push(Token::Lt);
                    i += 1;
                }
                continue;
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::GtEq);
                    i += 2;
                } else {
                    tokens.push(Token::Gt);
                    i += 1;
                }
                continue;
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::NotEq);
                    i += 2;
                    continue;
                } else {
                    return Err(DbError::Syntax(
                        "Unexpected '!' (did you mean '!='?)".into(),
                    ));
                }
            }
            '\'' => {
                // String literal: 'hello'
                i += 1;
                let start = i;
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
                if i >= chars.len() {
                    return Err(DbError::Syntax("Unterminated string literal".into()));
                }
                let s: String = chars[start..i].iter().collect();
                tokens.push(Token::StringLit(s));
                i += 1; // skip closing quote
                continue;
            }
            _ => {}
        }

        // Numbers (including negative integers like -42)
        if ch.is_ascii_digit()
            || (ch == '-' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit())
        {
            let start = i;
            i += 1;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let num_str: String = chars[start..i].iter().collect();
            let n: i64 = num_str
                .parse()
                .map_err(|_| DbError::Syntax(format!("Invalid integer: {num_str}")))?;
            tokens.push(Token::Number(n));
            continue;
        }

        // Identifiers and Keywords
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let token = match word.to_ascii_uppercase().as_str() {
                "CREATE" => Token::Create,
                "TABLE" => Token::Table,
                "INSERT" => Token::Insert,
                "INTO" => Token::Into,
                "VALUES" => Token::Values,
                "SELECT" => Token::Select,
                "FROM" => Token::From,
                "INNER" => Token::Inner,
                "JOIN" => Token::Join,
                "ON" => Token::On,
                "WHERE" => Token::Where,
                "AND" => Token::And,
                "OR" => Token::Or,
                "UPDATE" => Token::Update,
                "SET" => Token::Set,
                "DELETE" => Token::Delete,
                "BEGIN" => Token::Begin,
                "COMMIT" => Token::Commit,
                "ROLLBACK" => Token::Rollback,
                "SHOW" => Token::Show,
                "TABLES" => Token::Tables,
                "ORDER" => Token::Order,
                "BY" => Token::By,
                "ASC" => Token::Asc,
                "DESC" => Token::Desc,
                "LIMIT" => Token::Limit,
                "PRIMARY" => Token::Primary,
                "KEY" => Token::Key,
                "INT" => Token::IntType,
                "TEXT" => Token::TextType,
                "BOOL" => Token::BoolType,
                "TRUE" => Token::True,
                "FALSE" => Token::False,
                _ => Token::Ident(word),
            };
            tokens.push(token);
            continue;
        }

        return Err(DbError::Syntax(format!("Unexpected character: '{ch}'")));
    }

    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_select_query() {
        let tokens = tokenize("select name, age FROM users WHERE id >= 10;").unwrap();
        assert_eq!(
            tokens,
            vec![
                Token::Select,
                Token::Ident("name".into()),
                Token::Comma,
                Token::Ident("age".into()),
                Token::From,
                Token::Ident("users".into()),
                Token::Where,
                Token::Ident("id".into()),
                Token::GtEq,
                Token::Number(10),
                Token::Semicolon,
            ]
        );
    }

    #[test]
    fn rejects_unterminated_string() {
        let err = tokenize("INSERT INTO u VALUES ('oops);").err().unwrap();
        assert!(err.to_string().contains("Unterminated string"));
    }
}
