//! Binary serialization and deserialization for database rows (tuples).
//!
//! A `Value` represents a single typed cell (`INT`, `TEXT`, `BOOL`),
//! and a `Tuple` is an ordered list of `Value`s representing one table row.

use crate::error::{DbError, Result};

/// Supported column values in FerrumDB.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Value {
    Int(i64),
    Text(String),
    Bool(bool),
}

/// Type tags stored as 1 byte before each serialized value.
const TAG_INT: u8 = 1;
const TAG_TEXT: u8 = 2;
const TAG_BOOL: u8 = 3;

/// A single row in a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tuple {
    pub values: Vec<Value>,
}

impl Tuple {
    pub fn new(values: Vec<Value>) -> Self {
        Self { values }
    }

    /// Encode this row into a compact binary byte vector.
    ///
    /// Binary layout:
    /// [column_count: u16 (2 bytes, little-endian)]
    /// followed by each Value:
    ///   - Int(n)  -> [TAG_INT (1B)] [i64 in 8B little-endian]
    ///   - Text(s) -> [TAG_TEXT (1B)] [len: u32 (4B LE)] [UTF-8 bytes]
    ///   - Bool(b) -> [TAG_BOOL (1B)] [0 or 1 (1B)]
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let col_count: u16 = self
            .values
            .len()
            .try_into()
            .map_err(|_| DbError::Serialization("Too many columns in tuple".into()))?;

        let mut buf = Vec::new();
        buf.extend_from_slice(&col_count.to_le_bytes());

        for val in &self.values {
            match val {
                Value::Int(n) => {
                    buf.push(TAG_INT);
                    buf.extend_from_slice(&n.to_le_bytes());
                }
                Value::Text(s) => {
                    let bytes = s.as_bytes();
                    let len: u32 = bytes
                        .len()
                        .try_into()
                        .map_err(|_| DbError::Serialization("Text value too large".into()))?;
                    buf.push(TAG_TEXT);
                    buf.extend_from_slice(&len.to_le_bytes());
                    buf.extend_from_slice(bytes);
                }
                Value::Bool(b) => {
                    buf.push(TAG_BOOL);
                    buf.push(if *b { 1 } else { 0 });
                }
            }
        }

        Ok(buf)
    }

    /// Decode a row from raw bytes, returning the `Tuple` and how many bytes were consumed.
    pub fn from_bytes(data: &[u8]) -> Result<(Self, usize)> {
        let mut cursor = 0;

        let count_bytes = read_slice(data, &mut cursor, 2)?;
        let col_count = u16::from_le_bytes(count_bytes.try_into().unwrap()) as usize;

        let mut values = Vec::with_capacity(col_count);

        for _ in 0..col_count {
            let tag = read_slice(data, &mut cursor, 1)?[0];
            match tag {
                TAG_INT => {
                    let raw = read_slice(data, &mut cursor, 8)?;
                    let n = i64::from_le_bytes(raw.try_into().unwrap());
                    values.push(Value::Int(n));
                }
                TAG_TEXT => {
                    let len_raw = read_slice(data, &mut cursor, 4)?;
                    let len = u32::from_le_bytes(len_raw.try_into().unwrap()) as usize;
                    let str_raw = read_slice(data, &mut cursor, len)?;
                    let s = std::str::from_utf8(str_raw)
                        .map_err(|e| DbError::Serialization(format!("Invalid UTF-8: {e}")))?
                        .to_string();
                    values.push(Value::Text(s));
                }
                TAG_BOOL => {
                    let b = match read_slice(data, &mut cursor, 1)?[0] {
                        0 => false,
                        1 => true,
                        other => {
                            return Err(DbError::Serialization(format!(
                                "Invalid bool byte: {other}"
                            )))
                        }
                    };
                    values.push(Value::Bool(b));
                }
                other => {
                    return Err(DbError::Serialization(format!(
                        "Unknown value tag: {other}"
                    )))
                }
            }
        }

        Ok((Self { values }, cursor))
    }
}

/// Safely read `len` bytes from `data` starting at `*cursor`, advancing `*cursor`.
fn read_slice<'a>(data: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8]> {
    let end = cursor
        .checked_add(len)
        .ok_or_else(|| DbError::Serialization("Cursor overflow".into()))?;
    if end > data.len() {
        return Err(DbError::Serialization(format!(
            "Unexpected end of tuple bytes: needed {len} bytes at offset {cursor}, total {}",
            data.len()
        )));
    }
    let slice = &data[*cursor..end];
    *cursor = end;
    Ok(slice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_mixed_tuple() {
        let original = Tuple::new(vec![
            Value::Int(42),
            Value::Text("Alice".to_string()),
            Value::Bool(true),
            Value::Int(-99),
        ]);

        let bytes = original.to_bytes().unwrap();
        let (decoded, consumed) = Tuple::from_bytes(&bytes).unwrap();

        assert_eq!(decoded, original);
        assert_eq!(consumed, bytes.len());
    }

    #[test]
    fn rejects_truncated_bytes() {
        let original = Tuple::new(vec![Value::Text("hello world".into())]);
        let bytes = original.to_bytes().unwrap();
        let truncated = &bytes[..bytes.len() - 3];

        assert!(Tuple::from_bytes(truncated).is_err());
    }

    #[test]
    fn rejects_invalid_tag() {
        // 1 column, tag = 255 (invalid)
        let bad_bytes = [1, 0, 255];
        assert!(Tuple::from_bytes(&bad_bytes).is_err());
    }
}
