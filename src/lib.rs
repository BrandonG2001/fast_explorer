//! Fast Explorer: a dual-pane file manager inspired by Directory Opus.
//!
//! The crate is a library plus a thin binary (`main.rs`) so that benchmarks and
//! integration tests can call the same code the application runs.

pub mod app;
pub mod archive;
pub mod batch_rename;
pub mod bundled;
pub mod clipboard;
pub mod command;
pub mod dialog;
pub mod dnd;
pub mod entry;
pub mod error;
pub mod format;
pub mod lister;
pub mod ops;
pub mod pane;
pub mod preview;
pub mod search;
pub mod search_panel;
pub mod settings;
pub mod sidebar;
pub mod sort;
pub mod theme;
pub mod thumbnails;
pub mod watch;
