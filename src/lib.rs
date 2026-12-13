//! FerrumDB: A disk-backed, B+Tree-indexed SQL database engine built from scratch.

pub mod catalog;
pub mod error;
pub mod executor;
pub mod index;
pub mod planner;
pub mod sql;
pub mod storage;
#[cfg(target_arch = "wasm32")]
pub mod wasm;
