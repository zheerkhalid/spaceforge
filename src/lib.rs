//! SpaceForge: a disk space analyzer for Windows.
//!
//! The logic lives in this library so that it can be unit-tested; `main.rs`
//! only parses the command line and opens the window. Everything except the
//! window builds without the `gui` feature.
pub mod analysis;
pub mod cleanup;
pub mod cli;
pub mod demo;
pub mod drives;
pub mod export;
pub mod filetypes;
pub mod history;
pub mod junk;
pub mod remove;
pub mod scan;
pub mod selftest;
pub mod settings;
pub mod shellmenu;
pub mod snapshot;
pub mod sys;
pub mod tree;
pub mod treemap;
#[cfg(feature = "gui")]
pub mod ui;
pub mod util;
