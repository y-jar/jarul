//! Shared egui building blocks used by both the launcher and dmenu mode.
//!
//! * [`theme`]: translucent colors from the palette.
//! * [`tile`]: the one painter for grid tiles, list rows and text rows.
//! * [`panel`]: the rounded, blurred window panel and the search box.
//! * [`help`]: the key-binding and command reference screen.

pub mod help;
pub mod panel;
pub mod theme;
pub mod tile;
