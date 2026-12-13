//! System Catalog: stores and persists table schemas, heap page lists, and B+Tree roots.

use std::collections::HashMap;

use crate::catalog::schema::TableSchema;
use crate::error::{DbError, Result};
use crate::sql::ast::{ColumnDef, DataType};
use crate::storage::buffer_pool::BufferPoolManager;
use crate::storage::page::{PageId, PAGE_SIZE};

pub struct Catalog {
    pub tables: HashMap<String, TableSchema>,
    catalog_page_id: PageId,
}

impl Catalog {
    /// Load existing catalog from `Page 0 -> catalog_page_id`, or initialize an empty catalog.
    pub fn load(bpm: &mut BufferPoolManager) -> Result<Self> {
        let cat_pid = bpm.catalog_page_id()?;
        if cat_pid == 0 {
            return Ok(Self {
                tables: HashMap::new(),
                catalog_page_id: 0,
            });
        }

        let data_copy = {
            let page = bpm.fetch_page(cat_pid)?;
            page.data
        };
        bpm.unpin_page(cat_pid, false)?;

        let tables = Self::deserialize(&data_copy)?;
        Ok(Self {
            tables,
            catalog_page_id: cat_pid,
        })
    }

    /// Persist the current catalog to its dedicated 4 KB page on disk.
    pub fn save(&mut self, bpm: &mut BufferPoolManager) -> Result<()> {
        if self.catalog_page_id == 0 {
            let pid = bpm.new_page()?;
            self.catalog_page_id = pid;
            bpm.unpin_page(pid, true)?;
            bpm.set_catalog_page_id(pid)?;
        }

        let bytes = Self::serialize(&self.tables)?;
        if bytes.len() > PAGE_SIZE {
            return Err(DbError::Storage(
                "Catalog exceeds single 4 KB page limit".into(),
            ));
        }

        {
            let page = bpm.fetch_page_mut(self.catalog_page_id)?;
            page.data.fill(0);
            page.data[..bytes.len()].copy_from_slice(&bytes);
        }
        bpm.unpin_page(self.catalog_page_id, true)?;
        bpm.flush_page(self.catalog_page_id)?;
        Ok(())
    }

    pub fn get_table(&self, name: &str) -> Result<&TableSchema> {
        self.tables
            .get(name)
            .ok_or_else(|| DbError::Execution(format!("Table '{name}' does not exist")))
    }

    pub fn get_table_mut(&mut self, name: &str) -> Result<&mut TableSchema> {
        self.tables
            .get_mut(name)
            .ok_or_else(|| DbError::Execution(format!("Table '{name}' does not exist")))
    }

    fn serialize(tables: &HashMap<String, TableSchema>) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(tables.len() as u16).to_le_bytes());

        for table in tables.values() {
            write_str(&mut buf, &table.name);
            buf.extend_from_slice(&(table.columns.len() as u16).to_le_bytes());
            for col in &table.columns {
                write_str(&mut buf, &col.name);
                let dt_tag: u8 = match col.data_type {
                    DataType::Int => 1,
                    DataType::Text => 2,
                    DataType::Bool => 3,
                };
                buf.push(dt_tag);
                buf.push(if col.is_primary_key { 1 } else { 0 });
            }

            buf.extend_from_slice(&(table.heap_pages.len() as u32).to_le_bytes());
            for &pid in &table.heap_pages {
                buf.extend_from_slice(&pid.to_le_bytes());
            }

            match table.pk_index {
                Some((col_idx, root_pid)) => {
                    buf.push(1);
                    buf.extend_from_slice(&(col_idx as u16).to_le_bytes());
                    buf.extend_from_slice(&root_pid.to_le_bytes());
                }
                None => buf.push(0),
            }
        }
        Ok(buf)
    }

    fn deserialize(data: &[u8]) -> Result<HashMap<String, TableSchema>> {
        let mut c = 0;
        let table_count = read_u16(data, &mut c)? as usize;
        let mut tables = HashMap::with_capacity(table_count);

        for _ in 0..table_count {
            let name = read_str(data, &mut c)?;
            let col_count = read_u16(data, &mut c)? as usize;
            let mut columns = Vec::with_capacity(col_count);
            for _ in 0..col_count {
                let col_name = read_str(data, &mut c)?;
                let data_type = match read_u8(data, &mut c)? {
                    1 => DataType::Int,
                    2 => DataType::Text,
                    3 => DataType::Bool,
                    other => {
                        return Err(DbError::Serialization(format!(
                            "Invalid catalog DataType tag: {other}"
                        )))
                    }
                };
                let is_primary_key = read_u8(data, &mut c)? == 1;
                columns.push(ColumnDef {
                    name: col_name,
                    data_type,
                    is_primary_key,
                });
            }

            let heap_count = read_u32(data, &mut c)? as usize;
            let mut heap_pages = Vec::with_capacity(heap_count);
            for _ in 0..heap_count {
                heap_pages.push(read_u32(data, &mut c)?);
            }

            let pk_index = if read_u8(data, &mut c)? == 1 {
                let col_idx = read_u16(data, &mut c)? as usize;
                let root_pid = read_u32(data, &mut c)?;
                Some((col_idx, root_pid))
            } else {
                None
            };

            tables.insert(
                name.clone(),
                TableSchema {
                    name,
                    columns,
                    heap_pages,
                    pk_index,
                },
            );
        }

        Ok(tables)
    }
}

fn write_str(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    buf.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    buf.extend_from_slice(bytes);
}

fn read_u8(data: &[u8], c: &mut usize) -> Result<u8> {
    if *c >= data.len() {
        return Err(DbError::Serialization("Catalog unexpected EOF".into()));
    }
    let v = data[*c];
    *c += 1;
    Ok(v)
}

fn read_u16(data: &[u8], c: &mut usize) -> Result<u16> {
    if *c + 2 > data.len() {
        return Err(DbError::Serialization("Catalog unexpected EOF".into()));
    }
    let v = u16::from_le_bytes(data[*c..*c + 2].try_into().unwrap());
    *c += 2;
    Ok(v)
}

fn read_u32(data: &[u8], c: &mut usize) -> Result<u32> {
    if *c + 4 > data.len() {
        return Err(DbError::Serialization("Catalog unexpected EOF".into()));
    }
    let v = u32::from_le_bytes(data[*c..*c + 4].try_into().unwrap());
    *c += 4;
    Ok(v)
}

fn read_str(data: &[u8], c: &mut usize) -> Result<String> {
    let len = read_u16(data, c)? as usize;
    if *c + len > data.len() {
        return Err(DbError::Serialization("Catalog unexpected EOF".into()));
    }
    let s = std::str::from_utf8(&data[*c..*c + len])
        .map_err(|e| DbError::Serialization(format!("Invalid UTF-8 in catalog: {e}")))?
        .to_string();
    *c += len;
    Ok(s)
}
