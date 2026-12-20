//! Files that only the signed-in owner can open, kept by Kamio Links.
//!
//! These calls never go to `/api/v1/priv/blobs`, where every upload is public, and
//! never change who can open a file.

use serde::Deserialize;

use crate::{
    Client, Error, LIST_LIMIT, QUICK_TIMEOUT, REPLY_LIMIT, Result, encode_query, not_understood,
};

const FILES: &str = "/api/v1/priv/links/blobs";
/// The most that Kamio takes in one of these uploads.
const MAX_BYTES: usize = 1 << 20;

/// Who can open a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audience {
    Owner,
    Organization,
    Public,
    /// The server said something this version does not know.
    Unknown,
}

/// A file in the account's Links storage.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct LinksFile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    share: Option<String>,
    #[serde(default)]
    public_path: Option<String>,
    #[serde(default)]
    visibility: Option<String>,
}

impl LinksFile {
    /// A server that sends no `visibility` knows only private and published files, and
    /// `share` tells those apart.
    pub fn audience(&self) -> Audience {
        if self.share.is_some() || self.public_path.is_some() {
            return Audience::Public;
        }
        match self.visibility.as_deref() {
            None | Some("private") => Audience::Owner,
            Some("organization") => Audience::Organization,
            Some("public") => Audience::Public,
            Some(_) => Audience::Unknown,
        }
    }
}

impl Client {
    /// Uploads a file that only the owner can open. Each call makes a new file.
    pub fn put_private(&self, name: &str, text: &str) -> Result<LinksFile> {
        if text.len() > MAX_BYTES {
            return Err(Error::Invalid(
                "it is over Kamio's limit of 1 MiB for a private file",
            ));
        }
        let reply = self.authed(
            "PUT",
            &format!("{FILES}?name={}", encode_query(name)),
            Some(("application/octet-stream", text)),
            QUICK_TIMEOUT,
            REPLY_LIMIT,
        )?;
        let file: LinksFile =
            serde_json::from_slice(&reply.body).map_err(|_| not_understood(reply.status))?;
        file_path(&file.id).map_err(|_| not_understood(reply.status))?;
        if file.audience() != Audience::Owner {
            self.remove_private(&file.id)
                .map_err(|error| Error::Server {
                    status: reply.status,
                    message: format!(
                        "the file {} is not private, and deleting it failed: {error}",
                        file.id
                    ),
                })?;
            return Err(Error::Invalid(
                "Kamio did not keep the file private, so Neon deleted it there",
            ));
        }
        Ok(file)
    }

    /// The account's files in Links, whoever can open them.
    pub fn links_files(&self) -> Result<Vec<LinksFile>> {
        let reply = self.authed("GET", FILES, None, QUICK_TIMEOUT, LIST_LIMIT)?;
        serde_json::from_slice(&reply.body).map_err(|_| not_understood(reply.status))
    }

    /// Deletes a file from Links. One that is gone already is fine.
    pub fn remove_private(&self, id: &str) -> Result<()> {
        match self.authed("DELETE", &file_path(id)?, None, QUICK_TIMEOUT, REPLY_LIMIT) {
            Ok(_) | Err(Error::NotFound(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Where the owner can open the file, once signed in to Kamio in the browser.
    pub fn private_url(&self, id: &str) -> Result<String> {
        Ok(self.url(&file_path(id)?))
    }
}

fn file_path(id: &str) -> Result<String> {
    id.strip_prefix("file:")
        .filter(|rest| {
            !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .map(|rest| format!("{FILES}/file%3A{rest}"))
        .ok_or(Error::Invalid("the file id is not valid"))
}
