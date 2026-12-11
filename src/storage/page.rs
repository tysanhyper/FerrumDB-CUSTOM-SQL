//! Fixed-size 4 KB Slotted Page layout.
//!
//! Layout inside `[u8; 4096]`:
//! ```text
//! +-------------------------------------------------------------------+
//! | Header (8B): [num_slots: u16][free_start: u16][free_end: u16][pad] |
//! +-------------------------------------------------------------------+
//! | Slot Array (grows ->): [offset: u16, len: u16] ...                |
//! |                                                                   |
//! |                        <-- FREE SPACE -->                         |
//! |                                                                   |
//! | Tuple Data (<- grows):                   ... [tuple 1][tuple 0]   |
//! +-------------------------------------------------------------------+
//! ```

use crate::error::{DbError, Result};

pub const PAGE_SIZE: usize = 4096;
const HEADER_SIZE: usize = 8;
const SLOT_SIZE: usize = 4; // offset: u16 (2B) + len: u16 (2B)

pub type PageId = u32;
pub type SlotId = u16;

/// A single 4 KB page in memory (1:1 mirror of a 4 KB block on disk).
#[derive(Clone)]
pub struct Page {
    pub id: PageId,
    pub data: [u8; PAGE_SIZE],
}

impl Page {
    /// Create a zeroed-out page with an initialized slotted-page header.
    pub fn new(id: PageId) -> Self {
        let mut page = Self {
            id,
            data: [0u8; PAGE_SIZE],
        };
        page.set_num_slots(0);
        page.set_free_start(HEADER_SIZE as u16);
        page.set_free_end(PAGE_SIZE as u16);
        page
    }

    /// Wrap raw bytes read from disk into a `Page`.
    pub fn from_bytes(id: PageId, data: [u8; PAGE_SIZE]) -> Self {
        Self { id, data }
    }

    pub fn num_slots(&self) -> u16 {
        u16::from_le_bytes(self.data[0..2].try_into().unwrap())
    }

    fn set_num_slots(&mut self, n: u16) {
        self.data[0..2].copy_from_slice(&n.to_le_bytes());
    }

    fn free_start(&self) -> u16 {
        u16::from_le_bytes(self.data[2..4].try_into().unwrap())
    }

    fn set_free_start(&mut self, pos: u16) {
        self.data[2..4].copy_from_slice(&pos.to_le_bytes());
    }

    fn free_end(&self) -> u16 {
        u16::from_le_bytes(self.data[4..6].try_into().unwrap())
    }

    fn set_free_end(&mut self, pos: u16) {
        self.data[4..6].copy_from_slice(&pos.to_le_bytes());
    }

    /// How many contiguous free bytes remain between the slot array and tuple data.
    pub fn free_space(&self) -> usize {
        self.free_end().saturating_sub(self.free_start()) as usize
    }

    /// Insert a serialized tuple into this page, returning its `SlotId`,
    /// or `None` if there is not enough free space.
    pub fn insert_tuple(&mut self, tuple_bytes: &[u8]) -> Result<Option<SlotId>> {
        let needed = tuple_bytes.len() + SLOT_SIZE;
        if self.free_space() < needed {
            return Ok(None);
        }

        let old_end = self.free_end() as usize;
        let new_end = old_end - tuple_bytes.len();
        self.data[new_end..old_end].copy_from_slice(tuple_bytes);

        let slot_id = self.num_slots();
        let slot_offset = HEADER_SIZE + (slot_id as usize) * SLOT_SIZE;
        self.data[slot_offset..slot_offset + 2].copy_from_slice(&(new_end as u16).to_le_bytes());
        self.data[slot_offset + 2..slot_offset + 4]
            .copy_from_slice(&(tuple_bytes.len() as u16).to_le_bytes());

        self.set_num_slots(slot_id + 1);
        self.set_free_start((slot_offset + SLOT_SIZE) as u16);
        self.set_free_end(new_end as u16);

        Ok(Some(slot_id))
    }

    /// Read the raw bytes of a tuple by its `SlotId`.
    /// Returns `None` if the slot was deleted (len == 0).
    pub fn get_tuple(&self, slot_id: SlotId) -> Result<Option<&[u8]>> {
        if slot_id >= self.num_slots() {
            return Err(DbError::Storage(format!(
                "Slot {slot_id} out of bounds (num_slots={})",
                self.num_slots()
            )));
        }

        let (offset, len) = self.read_slot(slot_id);
        if len == 0 {
            return Ok(None);
        }

        let start = offset as usize;
        let end = start + len as usize;
        if end > PAGE_SIZE {
            return Err(DbError::Storage("Corrupted slot offset/length".into()));
        }

        Ok(Some(&self.data[start..end]))
    }

    /// Mark a slot as deleted (tombstone: length = 0).
    pub fn delete_tuple(&mut self, slot_id: SlotId) -> Result<bool> {
        if slot_id >= self.num_slots() {
            return Err(DbError::Storage(format!("Slot {slot_id} out of bounds")));
        }
        let (_, len) = self.read_slot(slot_id);
        if len == 0 {
            return Ok(false);
        }
        let slot_offset = HEADER_SIZE + (slot_id as usize) * SLOT_SIZE;
        self.data[slot_offset + 2..slot_offset + 4].copy_from_slice(&0u16.to_le_bytes());
        Ok(true)
    }

    fn read_slot(&self, slot_id: SlotId) -> (u16, u16) {
        let slot_offset = HEADER_SIZE + (slot_id as usize) * SLOT_SIZE;
        let offset = u16::from_le_bytes(self.data[slot_offset..slot_offset + 2].try_into().unwrap());
        let len =
            u16::from_le_bytes(self.data[slot_offset + 2..slot_offset + 4].try_into().unwrap());
        (offset, len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_read_and_delete_tuples() {
        let mut page = Page::new(1);
        let s0 = page.insert_tuple(b"row-zero").unwrap().unwrap();
        let s1 = page.insert_tuple(b"row-one-longer").unwrap().unwrap();

        assert_eq!(s0, 0);
        assert_eq!(s1, 1);
        assert_eq!(page.get_tuple(s0).unwrap(), Some(b"row-zero".as_slice()));
        assert_eq!(
            page.get_tuple(s1).unwrap(),
            Some(b"row-one-longer".as_slice())
        );

        assert!(page.delete_tuple(s0).unwrap());
        assert_eq!(page.get_tuple(s0).unwrap(), None);
        // s1 is unaffected!
        assert_eq!(
            page.get_tuple(s1).unwrap(),
            Some(b"row-one-longer".as_slice())
        );
    }

    #[test]
    fn returns_none_when_page_is_full() {
        let mut page = Page::new(1);
        let big_row = vec![0xAA; 3000];
        assert!(page.insert_tuple(&big_row).unwrap().is_some());
        // Second 3000-byte row cannot fit in remaining ~1084 bytes
        assert!(page.insert_tuple(&big_row).unwrap().is_none());
    }
}
