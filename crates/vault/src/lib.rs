//! A vault: a plain folder of Markdown notes that link to each other with
//! `[[wikilinks]]`.
//!
//! The files are the only state. Other programs, such as Obsidian, git or an
//! agent, may change them at any time, so reads go to disk and writes carry the
//! [`Revision`] they were based on.

mod arrange;
mod chosen;
mod error;
mod front_matter;
mod html;
mod inbox;
mod index;
mod link;
mod path;
mod private;
mod published;
mod vault;

pub use arrange::Moved;
pub use chosen::{chosen_kamio_server, chosen_vault, settings_file};
pub use error::{Error, Result};
pub use inbox::{Format, INBOX, InboxItem, NewAsset, Provenance, document, page};
pub use index::{Backlink, Hit, Index, Names, Outgoing, Resolution, search};
pub use link::{Link, links};
pub use path::{FolderPath, Kind, NotePath};
pub use private::{PrivateCopy, PrivateRecord};
pub use published::{Address, Record as Publication};
pub use vault::{Note, Revision, Stamp, Vault};

/// The front matter at the top of a note, with the fences around it.
pub fn front_matter(note: &str) -> Option<&str> {
    front_matter::split(note).0
}
