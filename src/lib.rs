//! akashic: a lifetime, lossless archive of AI coding-agent conversations.
//!
//! Pipeline: discover source files -> mirror raw bytes into the vault (never deleted)
//! -> parse the vault copy into a normalized schema -> index in SQLite with full-text search.
//! The vault is the source of truth; the index can always be rebuilt from it.

pub mod config;
pub mod model;
pub mod service;
pub mod setup;
pub mod share;
pub mod sources;
pub mod store;
pub mod sync;
pub mod util;
pub mod vault;
