//! UI-agnostic vault engine, Markdown/metadata/query/dataview/graph logic,
//! recovery history, and immutable [`snapshot::VaultSnapshot`] for Rustidian.
//!
//! This crate intentionally carries zero GUI (`egui`/`eframe`/`epaint`),
//! raster rendering (`resvg`/`syntect`/`ratex-*`/`mermaid-rs-renderer`), or
//! async HTTP/server (`tokio`/`axum`/`reqwest`) dependencies.

pub use rustidian_protocol;

pub mod assets;
pub mod autosave;
pub mod bookmarks;
pub mod callouts;
pub mod commands;
pub mod crdt;
pub mod dataview;
pub mod editor;
pub mod elsewhere;
pub mod excalidraw;
pub mod explorer_order;
pub mod folding;
pub mod frecency;
pub mod graph;
pub mod graph_layout;
pub mod highlight;
pub mod home_note;
pub mod html_import;
pub mod html_layout;
pub mod inline_style;
pub mod math;
pub mod metadata;
pub mod navigation;
pub mod note_aids;
pub mod operations;
pub mod paged;
pub mod paths;
pub mod phase_log;
pub mod query;
pub mod recovery;
pub mod recovery_capture;
pub mod search;
pub mod shared_behavior;
pub mod snapshot;
pub mod structure;
pub mod tab;
pub mod tables;
pub mod url_scheme;
pub mod vault;
pub mod vaults;
pub mod watcher;
pub mod workspaces;
