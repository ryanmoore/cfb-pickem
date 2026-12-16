//! Native adapter for `pickem-core`: [`core::Storage`] over a local SQLite
//! file, plus the importer that fills it from the legacy Django database and
//! the draft-season generator, which stays out of the Worker.

pub mod draft;
pub mod feed;
pub mod import;
pub mod serve;
pub mod storage;

pub use storage::{create, SqliteStorage};
