//! Buffer Pool Manager: caches 4 KB disk pages in RAM with LRU eviction.
//!
//! Why this exists:
//! Disk I/O is ~1,000x–100,000x slower than RAM. Instead of reading/writing the
//! `.fdb` file on every row access, the Buffer Pool keeps `pool_size` pages in
//! fixed RAM frames, tracks which ones are currently in use (`pin_count`) and
//! modified (`is_dirty`), and evicts Least Recently Used (LRU) unpinned frames
//! when space is needed.

use std::collections::{HashMap, VecDeque};

use crate::error::{DbError, Result};
use crate::storage::disk::DiskManager;
use crate::storage::page::{Page, PageId, PAGE_SIZE};

/// A single slot in RAM inside the Buffer Pool.
struct Frame {
    page: Page,
    pin_count: usize,
    is_dirty: bool,
}

impl Frame {
    fn empty() -> Self {
        Self {
            page: Page::new(0),
            pin_count: 0,
            is_dirty: false,
        }
    }
}

pub struct BufferPoolManager {
    disk: DiskManager,
    frames: Vec<Frame>,
    /// Maps `PageId` on disk -> `frame_id` in `self.frames`.
    page_table: HashMap<PageId, usize>,
    /// Unoccupied frames that have never been used yet.
    free_list: VecDeque<usize>,
    /// Eviction queue of unpinned `frame_id`s (front = oldest / LRU, back = newest / MRU).
    lru_queue: VecDeque<usize>,
}

impl BufferPoolManager {
    pub fn new(pool_size: usize, disk: DiskManager) -> Result<Self> {
        if pool_size == 0 {
            return Err(DbError::Storage(
                "BufferPoolManager pool_size must be at least 1".into(),
            ));
        }

        let mut frames = Vec::with_capacity(pool_size);
        let mut free_list = VecDeque::with_capacity(pool_size);
        for i in 0..pool_size {
            frames.push(Frame::empty());
            free_list.push_back(i);
        }

        Ok(Self {
            disk,
            frames,
            page_table: HashMap::new(),
            free_list,
            lru_queue: VecDeque::with_capacity(pool_size),
        })
    }

    /// Fetch a page for reading and pin it (`pin_count += 1`).
    /// Remember to call `unpin_page(page_id, false)` when done!
    pub fn fetch_page(&mut self, page_id: PageId) -> Result<&Page> {
        let frame_id = self.load_or_pin(page_id)?;
        Ok(&self.frames[frame_id].page)
    }

    /// Fetch a page for writing and pin it (`pin_count += 1`).
    /// Remember to call `unpin_page(page_id, true)` after modifying it!
    pub fn fetch_page_mut(&mut self, page_id: PageId) -> Result<&mut Page> {
        let frame_id = self.load_or_pin(page_id)?;
        Ok(&mut self.frames[frame_id].page)
    }

    /// Decrement `pin_count` for `page_id`. If `is_dirty` is true, marks the frame dirty.
    /// When `pin_count` reaches 0, the frame becomes eligible for LRU eviction.
    pub fn unpin_page(&mut self, page_id: PageId, is_dirty: bool) -> Result<()> {
        let &frame_id = self.page_table.get(&page_id).ok_or_else(|| {
            DbError::Storage(format!("Cannot unpin page {page_id}: not in buffer pool"))
        })?;

        let frame = &mut self.frames[frame_id];
        if frame.pin_count == 0 {
            return Err(DbError::Storage(format!(
                "Cannot unpin page {page_id}: pin_count is already 0"
            )));
        }

        if is_dirty {
            frame.is_dirty = true;
        }
        frame.pin_count -= 1;

        if frame.pin_count == 0 {
            // Add to the back (Most Recently Used) of the LRU eviction queue.
            self.lru_queue.push_back(frame_id);
        }

        Ok(())
    }

    /// Allocate a brand-new 4 KB page on disk, load it into a frame, and pin it.
    /// Caller must call `unpin_page(new_page_id, ...)` when done.
    pub fn new_page(&mut self) -> Result<PageId> {
        let frame_id = self.acquire_frame()?;
        let page_id = self.disk.allocate_page()?;

        self.frames[frame_id] = Frame {
            page: Page::new(page_id),
            pin_count: 1,
            is_dirty: true, // Header was initialized by Page::new(page_id)
        };
        self.page_table.insert(page_id, frame_id);

        Ok(page_id)
    }

    /// Write a specific dirty page to disk immediately.
    pub fn flush_page(&mut self, page_id: PageId) -> Result<()> {
        let &frame_id = self.page_table.get(&page_id).ok_or_else(|| {
            DbError::Storage(format!("Cannot flush page {page_id}: not in buffer pool"))
        })?;
        let frame = &mut self.frames[frame_id];
        if frame.is_dirty {
            self.disk.write_page(page_id, &frame.page.data)?;
            frame.is_dirty = false;
        }
        Ok(())
    }

    /// Write all dirty pages in the buffer pool to disk.
    pub fn flush_all(&mut self) -> Result<()> {
        let page_ids: Vec<PageId> = self.page_table.keys().copied().collect();
        for pid in page_ids {
            self.flush_page(pid)?;
        }
        Ok(())
    }

    pub fn disk_num_pages(&self) -> u32 {
        self.disk.num_pages()
    }

    pub fn catalog_page_id(&mut self) -> Result<PageId> {
        self.disk.catalog_page_id()
    }

    pub fn set_catalog_page_id(&mut self, page_id: PageId) -> Result<()> {
        self.disk.set_catalog_page_id(page_id)
    }

    /// Ensure `page_id` is in a frame, pin it, and return its `frame_id`.
    fn load_or_pin(&mut self, page_id: PageId) -> Result<usize> {
        if let Some(&frame_id) = self.page_table.get(&page_id) {
            let frame = &mut self.frames[frame_id];
            if frame.pin_count == 0 {
                // Remove from LRU queue while actively pinned.
                self.lru_queue.retain(|&id| id != frame_id);
            }
            frame.pin_count += 1;
            return Ok(frame_id);
        }

        // Cache miss: acquire a frame and read from disk.
        let frame_id = self.acquire_frame()?;
        let mut buf = [0u8; PAGE_SIZE];
        self.disk.read_page(page_id, &mut buf)?;

        self.frames[frame_id] = Frame {
            page: Page::from_bytes(page_id, buf),
            pin_count: 1,
            is_dirty: false,
        };
        self.page_table.insert(page_id, frame_id);

        Ok(frame_id)
    }

    /// Find a free frame or evict the Least Recently Used unpinned frame.
    fn acquire_frame(&mut self) -> Result<usize> {
        if let Some(frame_id) = self.free_list.pop_front() {
            return Ok(frame_id);
        }

        let victim_frame_id = self.lru_queue.pop_front().ok_or_else(|| {
            DbError::Storage("Buffer pool full: all pages are currently pinned".into())
        })?;

        let old_page_id = self.frames[victim_frame_id].page.id;
        if self.frames[victim_frame_id].is_dirty {
            self.disk
                .write_page(old_page_id, &self.frames[victim_frame_id].page.data)?;
        }
        self.page_table.remove(&old_page_id);

        Ok(victim_frame_id)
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
        std::env::temp_dir().join(format!("ferrumdb_bpm_{name}_{nanos}.fdb"))
    }

    #[test]
    fn evicts_lru_dirty_page_and_persists_to_disk() {
        let path = temp_db_path("evict");
        {
            let disk = DiskManager::open(&path).unwrap();
            // Pool size = 2 frames
            let mut bpm = BufferPoolManager::new(2, disk).unwrap();

            let p1 = bpm.new_page().unwrap();
            let p2 = bpm.new_page().unwrap();

            // Write a tuple to p1 and p2, then unpin p1 first (so p1 is LRU), then p2
            bpm.fetch_page_mut(p1)
                .unwrap()
                .insert_tuple(b"from-p1")
                .unwrap();
            bpm.unpin_page(p1, true).unwrap(); // unpin from fetch_page_mut
            bpm.unpin_page(p1, true).unwrap(); // unpin from new_page

            bpm.fetch_page_mut(p2)
                .unwrap()
                .insert_tuple(b"from-p2")
                .unwrap();
            bpm.unpin_page(p2, true).unwrap();
            bpm.unpin_page(p2, true).unwrap();

            // Allocating p3 must evict p1 (LRU) and flush p1's dirty data to disk!
            let p3 = bpm.new_page().unwrap();
            bpm.unpin_page(p3, true).unwrap();

            // Fetching p1 again reloads it from disk and still has "from-p1"!
            let reloaded = bpm.fetch_page(p1).unwrap();
            assert_eq!(reloaded.get_tuple(0).unwrap(), Some(b"from-p1".as_slice()));
            bpm.unpin_page(p1, false).unwrap();

            bpm.flush_all().unwrap();
        }

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn refuses_eviction_when_all_frames_pinned() {
        let path = temp_db_path("pinned");
        let disk = DiskManager::open(&path).unwrap();
        let mut bpm = BufferPoolManager::new(1, disk).unwrap();

        let _p1 = bpm.new_page().unwrap(); // still pinned!
        let err = bpm.new_page().err().unwrap();
        assert!(err.to_string().contains("all pages are currently pinned"));

        let _ = std::fs::remove_file(path);
    }
}
