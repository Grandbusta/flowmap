//! Feature-flow indexer.
//!
//! Pipeline: [`extract`] parses each file with oxc and records symbols, calls,
//! imports and Express registrations → [`resolve`] links them across files,
//! finds routes and traces flows → [`model::FeatureIndex`] is saved as JSON →
//! [`query`] ranks symbols and flows for a task → [`format`] prints pointers.

pub mod bm25;
pub mod build;
pub mod classify;
pub mod extract;
pub mod format;
pub mod model;
pub mod navigate;
pub mod query;
pub mod resolve;
pub mod text;

pub use build::{build_index, get_index, load_index, save_index};
pub use model::FeatureIndex;
pub use query::{QueryOptions, run_query};
