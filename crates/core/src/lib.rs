//! Rules of the confidence pool.
//!
//! This crate compiles without a wasm runtime, browser, or network, so it can
//! be tested in environments without access to those. Platform concerns live
//! behind [`storage::Storage`].

pub mod access;
pub mod api;
pub mod backup;
pub mod bracket;
pub mod cfbd;
pub mod history;
pub mod model;
pub mod results_feed;
pub mod scoring;
pub mod season_doc;
pub mod sigv4;
pub mod sql;
pub mod storage;

pub use model::*;
pub use scoring::{standings, validate_confidence_permutation, PermutationError, Standing};
pub use season_doc::SeasonDoc;
pub use storage::{Archive, PickChanges, Storage};
