//! Images: their formats, recipes and the engine that renders them.
//!
//! The pure parts, [`geometry`], [`recipe`], [`grammar`] and [`search`],
//! decide everything; [`engine`] runs libvips to apply it.

pub mod engine;
pub mod format;
pub mod geometry;
pub mod grammar;
pub mod info;
pub mod panel;
pub mod picker;
pub mod recipe;
pub mod search;
