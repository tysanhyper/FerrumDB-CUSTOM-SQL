//! Disk-backed B+Tree Index stored inside 4 KB BufferPoolManager pages.
//!
//! Maps `i64` keys -> `RecordId { page_id, slot_id }` in O(log N) page reads.
//!
//! Why B+Tree instead of a binary search tree or HashMap?
//! 1. High fanout (~200+ keys per 4 KB page) keeps tree height tiny (3–4 levels
//!    can index millions of rows).
//! 2. All values live in Leaf nodes, and Leaf nodes are linked together via
//!    `next_leaf` pointers—making range queries (`WHERE id BETWEEN 10 AND 50`)
//!    a fast sequential scan across leaves!

use crate::error::{DbError, Result};
use crate::storage::buffer_pool::BufferPoolManager;
use crate::storage::page::{PageId, SlotId, PAGE_SIZE};

const NODE_HEADER_SIZE: usize = 16;
const NODE_LEAF: u8 = 1;
const NODE_INTERNAL: u8 = 2;

/// Physical pointer to a row inside a slotted heap page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordId {
    pub page_id: PageId,
    pub slot_id: SlotId,
}

/// Default max keys per node for 4 KB pages (leaves plenty of room for 14B leaf entries
/// and 12B internal entries inside 4096 bytes).
pub const DEFAULT_MAX_KEYS: usize = 200;

enum Node {
    Leaf {
        next_leaf: PageId, // 0 means no next leaf
        entries: Vec<(i64, RecordId)>,
    },
    Internal {
        keys: Vec<i64>,
        children: Vec<PageId>, // always keys.len() + 1
    },
}

impl Node {
    fn from_page_bytes(data: &[u8; PAGE_SIZE]) -> Result<Self> {
        let node_type = data[0];
        let num_keys = u16::from_le_bytes(data[1..3].try_into().unwrap()) as usize;
        let mut cursor = NODE_HEADER_SIZE;

        match node_type {
            NODE_LEAF => {
                let next_leaf = u32::from_le_bytes(data[4..8].try_into().unwrap());
                let mut entries = Vec::with_capacity(num_keys);
                for _ in 0..num_keys {
                    let key = i64::from_le_bytes(data[cursor..cursor + 8].try_into().unwrap());
                    let page_id =
                        u32::from_le_bytes(data[cursor + 8..cursor + 12].try_into().unwrap());
                    let slot_id =
                        u16::from_le_bytes(data[cursor + 12..cursor + 14].try_into().unwrap());
                    entries.push((key, RecordId { page_id, slot_id }));
                    cursor += 14;
                }
                Ok(Node::Leaf { next_leaf, entries })
            }
            NODE_INTERNAL => {
                let mut keys = Vec::with_capacity(num_keys);
                let mut children = Vec::with_capacity(num_keys + 1);
                for _ in 0..num_keys {
                    let key = i64::from_le_bytes(data[cursor..cursor + 8].try_into().unwrap());
                    keys.push(key);
                    cursor += 8;
                }
                for _ in 0..=num_keys {
                    let child = u32::from_le_bytes(data[cursor..cursor + 4].try_into().unwrap());
                    children.push(child);
                    cursor += 4;
                }
                Ok(Node::Internal { keys, children })
            }
            other => Err(DbError::Storage(format!(
                "Invalid B+Tree node type byte: {other}"
            ))),
        }
    }

    fn write_to_page_bytes(&self, data: &mut [u8; PAGE_SIZE]) -> Result<()> {
        data.fill(0);
        let mut cursor = NODE_HEADER_SIZE;

        match self {
            Node::Leaf { next_leaf, entries } => {
                let needed = NODE_HEADER_SIZE + entries.len() * 14;
                if needed > PAGE_SIZE {
                    return Err(DbError::Storage("B+Tree leaf node overflow".into()));
                }
                data[0] = NODE_LEAF;
                data[1..3].copy_from_slice(&(entries.len() as u16).to_le_bytes());
                data[4..8].copy_from_slice(&next_leaf.to_le_bytes());

                for (key, rid) in entries {
                    data[cursor..cursor + 8].copy_from_slice(&key.to_le_bytes());
                    data[cursor + 8..cursor + 12].copy_from_slice(&rid.page_id.to_le_bytes());
                    data[cursor + 12..cursor + 14].copy_from_slice(&rid.slot_id.to_le_bytes());
                    cursor += 14;
                }
            }
            Node::Internal { keys, children } => {
                let needed = NODE_HEADER_SIZE + keys.len() * 8 + children.len() * 4;
                if needed > PAGE_SIZE {
                    return Err(DbError::Storage("B+Tree internal node overflow".into()));
                }
                data[0] = NODE_INTERNAL;
                data[1..3].copy_from_slice(&(keys.len() as u16).to_le_bytes());

                for key in keys {
                    data[cursor..cursor + 8].copy_from_slice(&key.to_le_bytes());
                    cursor += 8;
                }
                for child in children {
                    data[cursor..cursor + 4].copy_from_slice(&child.to_le_bytes());
                    cursor += 4;
                }
            }
        }
        Ok(())
    }
}

/// Result of inserting into a child: either fits cleanly, or split produced `(promoted_key, new_right_page_id)`.
enum InsertResult {
    Done,
    Split {
        promoted_key: i64,
        right_page_id: PageId,
    },
}

pub struct BPlusTree {
    pub root_page_id: PageId,
    max_keys: usize,
}

impl BPlusTree {
    /// Create a brand-new empty B+Tree on disk.
    pub fn create(bpm: &mut BufferPoolManager) -> Result<Self> {
        Self::create_with_max_keys(bpm, DEFAULT_MAX_KEYS)
    }

    pub fn create_with_max_keys(bpm: &mut BufferPoolManager, max_keys: usize) -> Result<Self> {
        let root_page_id = bpm.new_page()?;
        let empty_leaf = Node::Leaf {
            next_leaf: 0,
            entries: Vec::new(),
        };
        {
            let page = bpm.fetch_page_mut(root_page_id)?;
            empty_leaf.write_to_page_bytes(&mut page.data)?;
        }
        bpm.unpin_page(root_page_id, true)?; // unpin fetch_page_mut
        bpm.unpin_page(root_page_id, true)?; // unpin new_page
        Ok(Self {
            root_page_id,
            max_keys,
        })
    }

    /// Re-open an existing B+Tree from its saved `root_page_id`.
    pub fn open(root_page_id: PageId) -> Self {
        Self {
            root_page_id,
            max_keys: DEFAULT_MAX_KEYS,
        }
    }

    /// Point lookup: find `RecordId` for `key` in O(log N) page reads.
    pub fn search(&self, bpm: &mut BufferPoolManager, key: i64) -> Result<Option<RecordId>> {
        let leaf_id = self.find_leaf(bpm, self.root_page_id, key)?;
        let node = self.read_node(bpm, leaf_id)?;
        match node {
            Node::Leaf { entries, .. } => {
                match entries.binary_search_by_key(&key, |(k, _)| *k) {
                    Ok(idx) => Ok(Some(entries[idx].1)),
                    Err(_) => Ok(None),
                }
            }
            Node::Internal { .. } => Err(DbError::Storage("Expected leaf node".into())),
        }
    }

    /// Range scan: return all `(key, RecordId)` pairs where `start_key <= key <= end_key` in sorted order.
    pub fn range_scan(
        &self,
        bpm: &mut BufferPoolManager,
        start_key: i64,
        end_key: i64,
    ) -> Result<Vec<(i64, RecordId)>> {
        if start_key > end_key {
            return Ok(Vec::new());
        }

        let mut results = Vec::new();
        let mut current_leaf = self.find_leaf(bpm, self.root_page_id, start_key)?;

        while current_leaf != 0 {
            let node = self.read_node(bpm, current_leaf)?;
            match node {
                Node::Leaf { next_leaf, entries } => {
                    for (k, rid) in entries {
                        if k >= start_key && k <= end_key {
                            results.push((k, rid));
                        } else if k > end_key {
                            return Ok(results);
                        }
                    }
                    current_leaf = next_leaf;
                }
                Node::Internal { .. } => {
                    return Err(DbError::Storage("Expected leaf during range scan".into()))
                }
            }
        }

        Ok(results)
    }

    /// Insert `(key, rid)` into the B+Tree, splitting nodes and growing the root if needed.
    pub fn insert(
        &mut self,
        bpm: &mut BufferPoolManager,
        key: i64,
        rid: RecordId,
    ) -> Result<()> {
        match self.insert_recursive(bpm, self.root_page_id, key, rid)? {
            InsertResult::Done => Ok(()),
            InsertResult::Split {
                promoted_key,
                right_page_id,
            } => {
                // Root split! Allocate a new root Internal node pointing to old root + right_page_id.
                let new_root_id = bpm.new_page()?;
                let new_root = Node::Internal {
                    keys: vec![promoted_key],
                    children: vec![self.root_page_id, right_page_id],
                };
                self.write_node(bpm, new_root_id, &new_root)?;
                bpm.unpin_page(new_root_id, true)?; // unpin new_page
                self.root_page_id = new_root_id;
                Ok(())
            }
        }
    }

    fn insert_recursive(
        &self,
        bpm: &mut BufferPoolManager,
        page_id: PageId,
        key: i64,
        rid: RecordId,
    ) -> Result<InsertResult> {
        let node = self.read_node(bpm, page_id)?;

        match node {
            Node::Leaf {
                next_leaf,
                mut entries,
            } => {
                match entries.binary_search_by_key(&key, |(k, _)| *k) {
                    Ok(idx) => {
                        // Update existing key's RecordId
                        entries[idx].1 = rid;
                    }
                    Err(idx) => {
                        entries.insert(idx, (key, rid));
                    }
                }

                if entries.len() <= self.max_keys {
                    let updated = Node::Leaf { next_leaf, entries };
                    self.write_node(bpm, page_id, &updated)?;
                    return Ok(InsertResult::Done);
                }

                // Split leaf in half!
                let mid = entries.len() / 2;
                let right_entries = entries.split_off(mid);
                let promoted_key = right_entries[0].0;

                let right_page_id = bpm.new_page()?;
                let right_leaf = Node::Leaf {
                    next_leaf,
                    entries: right_entries,
                };
                self.write_node(bpm, right_page_id, &right_leaf)?;
                bpm.unpin_page(right_page_id, true)?; // unpin new_page

                let left_leaf = Node::Leaf {
                    next_leaf: right_page_id,
                    entries,
                };
                self.write_node(bpm, page_id, &left_leaf)?;

                Ok(InsertResult::Split {
                    promoted_key,
                    right_page_id,
                })
            }
            Node::Internal {
                mut keys,
                mut children,
            } => {
                let child_idx = Self::pick_child_index(&keys, key);
                let child_page_id = children[child_idx];

                match self.insert_recursive(bpm, child_page_id, key, rid)? {
                    InsertResult::Done => Ok(InsertResult::Done),
                    InsertResult::Split {
                        promoted_key,
                        right_page_id,
                    } => {
                        keys.insert(child_idx, promoted_key);
                        children.insert(child_idx + 1, right_page_id);

                        if keys.len() <= self.max_keys {
                            let updated = Node::Internal { keys, children };
                            self.write_node(bpm, page_id, &updated)?;
                            return Ok(InsertResult::Done);
                        }

                        // Split internal node: middle key moves UP (not copied!).
                        let mid = keys.len() / 2;
                        let right_keys = keys.split_off(mid + 1);
                        let up_key = keys.pop().unwrap();
                        let right_children = children.split_off(mid + 1);

                        let new_right_id = bpm.new_page()?;
                        let right_internal = Node::Internal {
                            keys: right_keys,
                            children: right_children,
                        };
                        self.write_node(bpm, new_right_id, &right_internal)?;
                        bpm.unpin_page(new_right_id, true)?; // unpin new_page

                        let left_internal = Node::Internal { keys, children };
                        self.write_node(bpm, page_id, &left_internal)?;

                        Ok(InsertResult::Split {
                            promoted_key: up_key,
                            right_page_id: new_right_id,
                        })
                    }
                }
            }
        }
    }

    fn find_leaf(&self, bpm: &mut BufferPoolManager, mut page_id: PageId, key: i64) -> Result<PageId> {
        loop {
            let node = self.read_node(bpm, page_id)?;
            match node {
                Node::Leaf { .. } => return Ok(page_id),
                Node::Internal { keys, children } => {
                    let idx = Self::pick_child_index(&keys, key);
                    page_id = children[idx];
                }
            }
        }
    }

    /// Find child index: first `i` where `key < keys[i]`, else `keys.len()`.
    fn pick_child_index(keys: &[i64], key: i64) -> usize {
        keys.partition_point(|&k| k <= key)
    }

    fn read_node(&self, bpm: &mut BufferPoolManager, page_id: PageId) -> Result<Node> {
        let page = bpm.fetch_page(page_id)?;
        let node = Node::from_page_bytes(&page.data)?;
        bpm.unpin_page(page_id, false)?;
        Ok(node)
    }

    fn write_node(&self, bpm: &mut BufferPoolManager, page_id: PageId, node: &Node) -> Result<()> {
        let page = bpm.fetch_page_mut(page_id)?;
        node.write_to_page_bytes(&mut page.data)?;
        bpm.unpin_page(page_id, true)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::disk::DiskManager;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_db_path(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("ferrumdb_btree_{name}_{nanos}.fdb"))
    }

    #[test]
    fn inserts_splits_and_searches_across_disk_reopen() {
        let path = temp_db_path("split");
        let root_id;
        {
            let disk = DiskManager::open(&path).unwrap();
            let mut bpm = BufferPoolManager::new(16, disk).unwrap();
            // Small max_keys = 4 forces multiple leaf + internal + root splits!
            let mut tree = BPlusTree::create_with_max_keys(&mut bpm, 4).unwrap();

            for i in (1..=50).rev() {
                let rid = RecordId {
                    page_id: i as u32,
                    slot_id: (i % 10) as u16,
                };
                tree.insert(&mut bpm, i, rid).unwrap();
            }

            root_id = tree.root_page_id;
            assert_ne!(root_id, 1, "Root should have split and moved to a new page");

            // Point lookups
            assert_eq!(
                tree.search(&mut bpm, 25).unwrap(),
                Some(RecordId {
                    page_id: 25,
                    slot_id: 5
                })
            );
            assert_eq!(tree.search(&mut bpm, 999).unwrap(), None);

            // Range scan across multiple linked leaf pages
            let range = tree.range_scan(&mut bpm, 12, 18).unwrap();
            let keys: Vec<i64> = range.iter().map(|(k, _)| *k).collect();
            assert_eq!(keys, vec![12, 13, 14, 15, 16, 17, 18]);

            bpm.flush_all().unwrap();
        }

        // Reopen from disk and verify persistence!
        {
            let disk = DiskManager::open(&path).unwrap();
            let mut bpm = BufferPoolManager::new(16, disk).unwrap();
            let tree = BPlusTree::open(root_id);
            assert_eq!(
                tree.search(&mut bpm, 42).unwrap(),
                Some(RecordId {
                    page_id: 42,
                    slot_id: 2
                })
            );
        }

        let _ = std::fs::remove_file(path);
    }
}
