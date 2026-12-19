//! Neon's window: an inbox and a file tree on the left, a Markdown editor on the right.

mod document;
pub mod library;
pub mod pane;
pub mod settings;
pub mod sidebar;
mod vim;
mod watch;
pub mod welcome;
pub mod workspace;

pub use workspace::run;
