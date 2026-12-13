//! Write-Ahead Log (WAL) for crash recovery & Durability (the 'D' in ACID).
//!
//! Each WAL record is:
//! `[len: u32 (4B LE)] [fnv1a_checksum: u32 (4B LE)] [sql_utf8_bytes: len B]`
//!
//! Before any mutating query (`CREATE`, `INSERT`, `UPDATE`, `DELETE`) is
//! acknowledged, it is appended to `<db>.wal` and `sync_all()`ed to disk.
//! On clean `flush()` / checkpoint, the WAL is truncated.
//! On crash + reopen, `Wal::read_records()` replays all intact records and
//! safely stops if a torn/corrupted tail record is encountered.

#[cfg(not(target_arch = "wasm32"))]
use std::fs::{File, OpenOptions};
#[cfg(not(target_arch = "wasm32"))]
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::error::Result;

#[cfg(target_arch = "wasm32")]
pub struct Wal {
    path: PathBuf,
}

#[cfg(target_arch = "wasm32")]
impl Wal {
    pub fn path_for(db_path: &Path) -> PathBuf {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(".wal");
        PathBuf::from(os)
    }
    pub fn open(db_path: &Path) -> Result<Self> {
        Ok(Self {
            path: Self::path_for(db_path),
        })
    }
    pub fn append(&mut self, _sql: &str) -> Result<()> {
        Ok(())
    }
    pub fn read_records(&mut self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    pub fn truncate(&mut self) -> Result<()> {
        Ok(())
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub struct Wal {
    path: PathBuf,
    file: File,
}

#[cfg(not(target_arch = "wasm32"))]

impl Wal {
    /// Derive the `.wal` path for a given `.fdb` database path (e.g., `app.fdb` -> `app.fdb.wal`).
    pub fn path_for(db_path: &Path) -> PathBuf {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(".wal");
        PathBuf::from(os)
    }

    pub fn open(db_path: &Path) -> Result<Self> {
        let path = Self::path_for(db_path);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        Ok(Self { path, file })
    }

    /// Append a SQL mutation to the WAL and `fsync` it to physical disk.
    pub fn append(&mut self, sql: &str) -> Result<()> {
        let bytes = sql.as_bytes();
        let len = bytes.len() as u32;
        let checksum = fnv1a_32(bytes);

        self.file.seek(SeekFrom::End(0))?;
        self.file.write_all(&len.to_le_bytes())?;
        self.file.write_all(&checksum.to_le_bytes())?;
        self.file.write_all(bytes)?;
        self.file.sync_all()?;
        Ok(())
    }

    /// Read all valid, checksum-verified records from the WAL for crash recovery.
    /// Stops gracefully if a torn/partial record is found at the tail (mid-crash write).
    pub fn read_records(&mut self) -> Result<Vec<String>> {
        self.file.seek(SeekFrom::Start(0))?;
        let mut buf = Vec::new();
        self.file.read_to_end(&mut buf)?;

        let mut records = Vec::new();
        let mut cursor = 0;

        while cursor + 8 <= buf.len() {
            let len = u32::from_le_bytes(buf[cursor..cursor + 4].try_into().unwrap()) as usize;
            let expected_sum = u32::from_le_bytes(buf[cursor + 4..cursor + 8].try_into().unwrap());
            cursor += 8;

            if cursor + len > buf.len() {
                // Torn write at tail — stop recovery here.
                break;
            }

            let payload = &buf[cursor..cursor + len];
            cursor += len;

            if fnv1a_32(payload) != expected_sum {
                // Corrupted tail record — stop recovery here.
                break;
            }

            if let Ok(sql) = std::str::from_utf8(payload) {
                records.push(sql.to_string());
            } else {
                break;
            }
        }

        Ok(records)
    }

    /// Checkpoint: clear the WAL after all dirty pages have been flushed to `.fdb`.
    pub fn truncate(&mut self) -> Result<()> {
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.sync_all()?;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c9dc5;
    for &b in bytes {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x01000193);
    }
    hash
}
