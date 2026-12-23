//! The egui user interface.
mod app;
mod bidi;
mod charts;
mod cleanup_view;
mod compare_view;
mod drives_view;
mod junk_view;
mod lists_view;
mod settings_view;
mod theme;
mod tree_view;
mod treemap_view;
mod widgets;

pub use app::{run, Options};
