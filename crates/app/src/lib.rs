//! Neon's window: an inbox and a file tree on the left, a Markdown editor on the right.

pub mod bookmarks;
pub mod brand;
pub mod deep_link;
pub mod deploy;
mod document;
pub mod factory;
#[cfg(target_os = "linux")]
pub mod instance;
pub mod kamio_view;
pub mod library;
pub mod look;
pub mod pane;
pub mod publications;
pub mod publish;
pub mod release;
pub mod release_bar;
pub mod settings;
pub mod settings_page;
pub mod sidebar;
pub mod skill_links;
pub mod skills;
mod viewer;
mod vim;
mod watch;
pub mod web;
pub mod welcome;
pub mod workspace;

pub use workspace::run;
