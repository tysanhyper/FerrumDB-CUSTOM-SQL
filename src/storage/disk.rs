//! DiskManager: reads, writes, and allocates 4 KB pages in a single `.fdb` binary file.
//!
//! Page 0 is reserved as the File Header Page containing:
//! - Magic bytes (`FERRUMDB`, 8 bytes) to reject non-FerrumDB files
//! - Format version (u32, 4 bytes)
//! - Catalog root PageId (u32, 4 bytes)

#[cfg(not(target_arch = "wasm32"))]
use std::fs::{File, OpenOptions};
#[cfg(not(target_arch = "wasm32"))]
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::error::{DbError, Result};
use crate::storage::page::{PageId, PAGE_SIZE};

pub const MAGIC_BYTES: &[u8; 8] = b"FERRUMDB";
pub const FORMAT_VERSION: u32 = 1;

#[cfg(not(target_arch = "wasm32"))]
pub struct DiskManager {
    file: File,
    num_pages: u32,
}

#[cfg(target_arch = "wasm32")]
pub struct DiskManager {
    pages: Vec<[u8; PAGE_SIZE]>,
    num_pages: u32,
}

#[cfg(target_arch = "wasm32")]
impl DiskManager {
    pub fn open<P: AsRef<Path>>(_path: P) -> Result<Self> {
        let mut header = [0u8; PAGE_SIZE];
        header[0..8].copy_from_slice(MAGIC_BYTES);
        header[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        Ok(Self {
            pages: vec![header],
            num_pages: 1,
        })
    }

    pub fn read_page(&mut self, page_id: PageId, buf: &mut [u8; PAGE_SIZE]) -> Result<()> {
        if page_id >= self.num_pages {
            return Err(DbError::Storage(format!(
                "PageId {page_id} out of range (num_pages={})",
                self.num_pages
            )));
        }
        buf.copy_from_slice(&self.pages[page_id as usize]);
        Ok(())
    }

    pub fn write_page(&mut self, page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<()> {
        if page_id as usize >= self.pages.len() {
            self.pages.resize(page_id as usize + 1, [0u8; PAGE_SIZE]);
        }
        self.pages[page_id as usize].copy_from_slice(buf);
        Ok(())
    }

    pub fn allocate_page(&mut self) -> Result<PageId> {
        let page_id = self.num_pages;
        self.num_pages += 1;
        self.pages.push([0u8; PAGE_SIZE]);
        Ok(page_id)
    }

    pub fn num_pages(&self) -> u32 {
        self.num_pages
    }

    pub fn catalog_page_id(&mut self) -> Result<PageId> {
        let mut header = [0u8; PAGE_SIZE];
        self.read_page(0, &mut header)?;
        Ok(u32::from_le_bytes(header[12..16].try_into().unwrap()))
    }

    pub fn set_catalog_page_id(&mut self, page_id: PageId) -> Result<()> {
        let mut header = [0u8; PAGE_SIZE];
        self.read_page(0, &mut header)?;
        header[12..16].copy_from_slice(&page_id.to_le_bytes());
        self.write_page(0, &header)
    }
}

#[cfg(not(target_arch = "wasm32"))]

impl DiskManager {
    /// Open an existing `.fdb` file (verifying magic bytes!) or create a new one with Page 0 header.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;

        let file_len = file.metadata()?.len();
        if file_len == 0 {
            let mut dm = Self { file, num_pages: 1 };
            dm.write_header_page()?;
            Ok(dm)
        } else {
            if file_len % PAGE_SIZE as u64 != 0 {
                return Err(DbError::Storage(format!(
                    "Corrupted DB file: size {file_len} is not a multiple of {PAGE_SIZE}"
                )));
            }
            let num_pages = (file_len / PAGE_SIZE as u64) as u32;
            let mut dm = Self { file, num_pages };
            dm.verify_header_page()?;
            Ok(dm)
        }
    }

    fn write_header_page(&mut self) -> Result<()> {
        let mut header = [0u8; PAGE_SIZE];
        header[0..8].copy_from_slice(MAGIC_BYTES);
        header[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        self.write_page(0, &header)
    }

    fn verify_header_page(&mut self) -> Result<()> {
        let mut header = [0u8; PAGE_SIZE];
        self.read_page(0, &mut header)?;
        if &header[0..8] != MAGIC_BYTES {
            return Err(DbError::Storage(
                "Invalid database file: magic bytes mismatch (not a FerrumDB file)".into(),
            ));
        }
        let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
        if version != FORMAT_VERSION {
            return Err(DbError::Storage(format!(
                "Unsupported FerrumDB format version: {version}"
            )));
        }
        Ok(())
    }

    /// Read a 4 KB page from disk into `buf`.
    pub fn read_page(&mut self, page_id: PageId, buf: &mut [u8; PAGE_SIZE]) -> Result<()> {
        if page_id >= self.num_pages {
            return Err(DbError::Storage(format!(
                "PageId {page_id} out of range (num_pages={})",
                self.num_pages
            )));
        }
        let offset = (page_id as u64) * (PAGE_SIZE as u64);
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(buf)?;
        Ok(())
    }

    /// Write a 4 KB page from `buf` to disk and flush to OS.
    pub fn write_page(&mut self, page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<()> {
        let offset = (page_id as u64) * (PAGE_SIZE as u64);
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(buf)?;
        self.file.flush()?;
        Ok(())
    }

    /// Allocate a fresh zeroed 4 KB page on disk and return its new `PageId`.
    pub fn allocate_page(&mut self) -> Result<PageId> {
        let page_id = self.num_pages;
        self.num_pages += 1;
        let zero_page = [0u8; PAGE_SIZE];
        self.write_page(page_id, &zero_page)?;
        Ok(page_id)
    }

    pub fn num_pages(&self) -> u32 {
        self.num_pages
    }

    /// Read the catalog root `PageId` stored in Page 0 bytes `12..16` (`0` = no catalog yet).
    pub fn catalog_page_id(&mut self) -> Result<PageId> {
        let mut header = [0u8; PAGE_SIZE];
        self.read_page(0, &mut header)?;
        Ok(u32::from_le_bytes(header[12..16].try_into().unwrap()))
    }

    /// Persist the catalog root `PageId` into Page 0 bytes `12..16`.
    pub fn set_catalog_page_id(&mut self, page_id: PageId) -> Result<()> {
        let mut header = [0u8; PAGE_SIZE];
        self.read_page(0, &mut header)?;
        header[12..16].copy_from_slice(&page_id.to_le_bytes());
        self.write_page(0, &header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_db_path(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("ferrumdb_{name}_{nanos}.fdb"))
    }

    #[test]
    fn creates_and_reopens_with_magic_bytes() {
        let path = temp_db_path("magic");
        {
            let mut dm = DiskManager::open(&path).unwrap();
            assert_eq!(dm.num_pages(), 1);
            let pid = dm.allocate_page().unwrap();
            assert_eq!(pid, 1);

            let mut page = [0u8; PAGE_SIZE];
            page[0..5].copy_from_slice(b"hello");
            dm.write_page(pid, &page).unwrap();
        }

        // Reopen same file from disk
        let mut dm2 = DiskManager::open(&path).unwrap();
        assert_eq!(dm2.num_pages(), 2);
        let mut buf = [0u8; PAGE_SIZE];
        dm2.read_page(1, &mut buf).unwrap();
        assert_eq!(&buf[0..5], b"hello");

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_non_ferrumdb_file() {
        let path = temp_db_path("bad_magic");
        let fake_data = [0x42u8; PAGE_SIZE];
        std::fs::write(&path, fake_data).unwrap();

        let err = DiskManager::open(&path).err().unwrap();
        assert!(err.to_string().contains("magic bytes mismatch"));

        let _ = std::fs::remove_file(path);
    }
}
