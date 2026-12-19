//! Neon's window: an inbox and projects on the left, a Markdown editor on the right.

mod document;
pub mod library;
pub mod pane;
pub mod sidebar;
mod watch;
pub mod workspace;

pub use workspace::run;
