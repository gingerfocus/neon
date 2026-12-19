//! Neon's window: an inbox and a file tree on the left, a Markdown editor on the right.

mod document;
pub mod library;
pub mod pane;
mod publications;
pub mod publish;
pub mod release;
pub mod release_bar;
pub mod settings;
pub mod sidebar;
mod viewer;
mod vim;
mod watch;
pub mod web;
pub mod welcome;
pub mod workspace;

pub use workspace::run;
