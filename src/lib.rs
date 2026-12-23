//! terkit's tools, tergi among them, and the parts they share. `tool`
//! picks one.

#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod app;
pub mod config;
pub mod exe;
pub mod git;
pub mod highlight;
pub mod program_status;
pub mod resume;
pub mod rex;
pub mod state;
pub mod terdiff;
pub mod terdown;
pub mod terminal;
pub mod tess;
pub mod theme;
pub mod tool;
pub mod ui;
pub mod util;
pub mod watch;
