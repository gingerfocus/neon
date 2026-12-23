//! Remembers which private files on Kamio are copies of the vault's documents.
//!
//! They are kept apart from the public addresses, so that neither is ever taken for
//! the other.

use std::fs::File;

use serde_json::{Value, json};

use crate::{NotePath, Result, Revision, Vault, published};

const FILE: &str = "private.json";

/// A file on Kamio that was uploaded for its owner only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateCopy {
    /// The Kamio server that has it.
    pub server: String,
    /// What the server calls it.
    pub id: String,
    /// The file name it was sent with.
    pub name: String,
    /// The text that was sent.
    pub text: Revision,
}

/// A copy and the document it was made from. The document is `None` once it is
/// deleted: the copy is still there, but a new document at the same path is not its.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateRecord {
    pub page: Option<NotePath>,
    pub copy: PrivateCopy,
}

impl Vault {
    /// Waits for its turn to save a document and replace its private copy, and holds it
    /// until the result drops, also against other processes. Without it, an upload that
    /// ends late would take a newer copy for an older one and delete it.
    ///
    /// This is not the write lock, so other work on the vault goes on during an upload.
    /// Take it before anything that writes.
    pub fn lock_private(&self) -> Result<File> {
        self.lock_on("private.lock")
    }

    /// The private copies of a document, oldest first. `text` is its [`crate::document`]: one
    /// that Neon did not see move is known by that.
    pub fn private_copies(&self, page: &NotePath, text: &Revision) -> Result<Vec<PrivateCopy>> {
        Ok(self.private_copies_among(&self.private_records()?, page, text))
    }

    /// [`Vault::private_copies`] for a caller that has read the records already.
    pub fn private_copies_among(
        &self,
        records: &[PrivateRecord],
        page: &NotePath,
        text: &Revision,
    ) -> Vec<PrivateCopy> {
        self.copies_of(records, page, text)
            .into_iter()
            .map(|at| records[at].copy.clone())
            .collect()
    }

    /// Remembers the copy of a document that was just published. Whatever was known
    /// about its path belongs to another document, which is gone.
    pub fn keep_first_private(&self, page: &NotePath, copy: PrivateCopy) -> Result<()> {
        self.change_private(|records| {
            for record in records.iter_mut() {
                record.page.take_if(|known| known == page);
            }
            records.push(self.record(page, copy));
        })
    }

    /// Remembers a new copy of a document that had the text `before`. Returns the older
    /// copies on that server, which stay remembered until [`Vault::drop_private`].
    pub fn keep_next_private(
        &self,
        page: &NotePath,
        copy: PrivateCopy,
        before: &Revision,
    ) -> Result<Vec<PrivateCopy>> {
        let mut older = Vec::new();
        self.change_private(|records| {
            let next = self.record(page, copy);
            for at in self.copies_of(records, page, before) {
                let record = &mut records[at];
                record.page.clone_from(&next.page);
                if record.copy.server == next.copy.server {
                    older.push(record.copy.clone());
                }
            }
            records.push(next);
        })?;
        Ok(older)
    }

    /// Forgets a copy that is no longer on its server.
    pub fn drop_private(&self, copy: &PrivateCopy) -> Result<()> {
        self.change_private(|records| {
            records.retain(|record| {
                (&record.copy.server, &record.copy.id) != (&copy.server, &copy.id)
            });
        })
    }

    /// All remembered copies, including those whose document was deleted.
    pub fn private_records(&self) -> Result<Vec<PrivateRecord>> {
        self.read_records(FILE, from_json)
    }

    fn change_private(&self, change: impl FnOnce(&mut Vec<PrivateRecord>)) -> Result<()> {
        let _lock = self.lock()?;
        self.change_private_locked(change)
    }

    /// The caller must hold the lock.
    pub(crate) fn change_private_locked(
        &self,
        change: impl FnOnce(&mut Vec<PrivateRecord>),
    ) -> Result<()> {
        self.change_records_in(FILE, from_json, to_json, change)
    }

    /// A document that moved during its upload is looked for by its text: if just one
    /// document has it, that is the one. Otherwise it is known by its text from then on.
    fn record(&self, page: &NotePath, copy: PrivateCopy) -> PrivateRecord {
        let page = if self.stamp(page).is_some() {
            Some(page.clone())
        } else {
            self.only_one_with(&copy.text)
        };
        PrivateRecord { page, copy }
    }

    fn only_one_with(&self, text: &Revision) -> Option<NotePath> {
        let has = |path: &NotePath| {
            self.read(path)
                .is_ok_and(|note| Revision::of(crate::document(path, &note.text)) == *text)
        };
        let mut found = self.list().ok()?.into_iter().filter(has);
        let one = found.next()?;
        found.next().is_none().then_some(one)
    }

    /// Which records are of this document. Text only counts for a record whose own
    /// document is gone, since two documents may say the same.
    fn copies_of(&self, records: &[PrivateRecord], page: &NotePath, text: &Revision) -> Vec<usize> {
        let which = |is: &dyn Fn(&PrivateRecord) -> bool| -> Vec<usize> {
            (0..records.len()).filter(|&at| is(&records[at])).collect()
        };
        let known = which(&|record| record.page.as_ref() == Some(page));
        if !known.is_empty() {
            return known;
        }
        let is_gone = |known: &NotePath| self.stamp(known).is_none();
        let same =
            which(&|record| record.copy.text == *text && record.page.as_ref().is_none_or(is_gone));
        // The older copies of the same document, whose deletion is still to be retried,
        // come with it.
        match same.first().map(|&at| &records[at].page) {
            None => Vec::new(),
            Some(None) => same[..1].to_vec(),
            Some(Some(gone)) => which(&|record| record.page.as_ref() == Some(gone)),
        }
    }
}

fn to_json(records: &[PrivateRecord]) -> Value {
    let record = |record: &PrivateRecord| {
        json!({
            "page": published::page_json(record.page.as_ref()),
            "server": record.copy.server,
            "id": record.copy.id,
            "name": record.copy.name,
            "sha256": record.copy.text.as_str(),
        })
    };
    records.iter().map(record).collect()
}

fn from_json(value: &Value) -> Option<PrivateRecord> {
    let text = |key| value.get(key)?.as_str();
    Some(PrivateRecord {
        page: published::page_from(value)?,
        copy: PrivateCopy {
            server: text("server")?.to_owned(),
            id: text("id")?.to_owned(),
            name: text("name")?.to_owned(),
            text: Revision::from_hex(text("sha256")?),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FolderPath, Format, NewAsset, document};

    const SERVER: &str = "https://kamio.ink";

    fn np(path: &str) -> NotePath {
        NotePath::new(path).unwrap()
    }

    fn copy(id: &str, text: &str) -> PrivateCopy {
        PrivateCopy {
            server: SERVER.into(),
            id: format!("file:{id}"),
            name: "A.md".into(),
            text: Revision::of(text),
        }
    }

    fn vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        (dir, vault)
    }

    fn ids(vault: &Vault, page: &str, text: &str) -> Vec<String> {
        let found = vault.private_copies(&np(page), &Revision::of(text));
        found.unwrap().into_iter().map(|copy| copy.id).collect()
    }

    #[test]
    fn a_copy_follows_its_document_and_stays_out_of_the_public_addresses() {
        let (_dir, vault) = vault();
        vault.create(&np("Inbox/A.md"), "now").unwrap();
        vault
            .keep_first_private(&np("Inbox/A.md"), copy("1", "now"))
            .unwrap();
        vault
            .move_note(&np("Inbox/A.md"), &np("Work/B.md"))
            .unwrap();
        let (from, to) = (FolderPath::new("Work"), FolderPath::new("Done"));
        vault.move_folder(&from.unwrap(), &to.unwrap()).unwrap();
        assert_eq!(ids(&vault, "Done/B.md", "changed"), ["file:1"]);
        assert!(ids(&vault, "Inbox/A.md", "changed").is_empty());
        assert!(vault.publications().unwrap().is_empty());
    }

    #[test]
    fn a_damaged_list_of_public_addresses_does_not_stop_a_copy_from_following() {
        let (dir, vault) = vault();
        vault.create(&np("A.md"), "now").unwrap();
        vault
            .keep_first_private(&np("A.md"), copy("1", "now"))
            .unwrap();
        std::fs::write(dir.path().join(".neon/published.json"), "[{").unwrap();
        vault.move_note(&np("A.md"), &np("B.md")).unwrap();
        assert_eq!(ids(&vault, "B.md", "changed"), ["file:1"]);
        let (copies, done) = vault.pages_deleted(|page| *page == np("B.md"));
        assert!(done.is_err());
        // Its copy is still handed back to be deleted from Kamio.
        assert_eq!(copies, [copy("1", "now")]);
        assert_eq!(vault.private_records().unwrap()[0].page, None);
    }

    #[test]
    fn deleting_a_document_hands_back_its_copies_to_delete_from_kamio() {
        let (_dir, vault) = vault();
        for (page, id) in [("Inbox/A.md", "1"), ("Inbox/B.md", "2"), ("C.md", "3")] {
            vault.create(&np(page), "now").unwrap();
            vault
                .keep_first_private(&np(page), copy(id, "now"))
                .unwrap();
        }
        let (gone, done) = vault.pages_deleted(|page| page.as_str().starts_with("Inbox/"));
        done.unwrap();
        let gone: Vec<String> = gone.into_iter().map(|copy| copy.id).collect();
        assert_eq!(gone, ["file:1", "file:2"]);
        // They stay remembered, apart from any new document, until Kamio lets them go.
        assert_eq!(vault.private_records().unwrap().len(), 3);
        assert!(ids(&vault, "Inbox/A.md", "other").is_empty());
        let again = vault.pages_deleted(|page| page.as_str().starts_with("Inbox/"));
        assert!(again.0.is_empty());
    }

    #[test]
    fn a_document_moved_during_its_upload_keeps_its_copy() {
        let (_dir, vault) = vault();
        vault.create(&np("Inbox/A.md"), "now").unwrap();
        vault
            .move_note(&np("Inbox/A.md"), &np("Work/B.md"))
            .unwrap();
        vault
            .keep_first_private(&np("Inbox/A.md"), copy("1", "now"))
            .unwrap();
        let (gone, _) = vault.pages_deleted(|page| *page == np("Work/B.md"));
        assert_eq!(gone, [copy("1", "now")]);
    }

    #[test]
    fn a_document_moved_outside_neon_brings_all_its_copies() {
        let (dir, vault) = vault();
        vault.create(&np("A.md"), "two").unwrap();
        vault
            .keep_first_private(&np("A.md"), copy("1", "one"))
            .unwrap();
        vault
            .keep_next_private(&np("A.md"), copy("2", "two"), &Revision::of("one"))
            .unwrap();
        std::fs::rename(dir.path().join("A.md"), dir.path().join("C.md")).unwrap();
        let older = vault.keep_next_private(&np("C.md"), copy("3", "three"), &Revision::of("two"));
        let older: Vec<String> = older.unwrap().into_iter().map(|copy| copy.id).collect();
        // The first one, whose deletion failed, is still tried again.
        assert_eq!(older, ["file:1", "file:2"]);
        assert_eq!(ids(&vault, "C.md", "x"), ["file:1", "file:2", "file:3"]);
    }

    #[test]
    fn a_new_copy_returns_the_older_ones_until_they_are_dropped() {
        let (_dir, vault) = vault();
        vault.create(&np("A.md"), "two").unwrap();
        vault
            .keep_first_private(&np("A.md"), copy("1", "one"))
            .unwrap();
        let elsewhere = PrivateCopy {
            server: "https://other.example".into(),
            ..copy("x", "one")
        };
        let before = Revision::of("one");
        vault
            .keep_next_private(&np("A.md"), elsewhere, &before)
            .unwrap();
        let older = vault.keep_next_private(&np("A.md"), copy("2", "two"), &before);
        // One on another server cannot be deleted through this one.
        assert_eq!(older.unwrap(), [copy("1", "one")]);
        assert_eq!(ids(&vault, "A.md", "two"), ["file:1", "file:x", "file:2"]);
        vault.drop_private(&copy("1", "one")).unwrap();
        assert_eq!(ids(&vault, "A.md", "two"), ["file:x", "file:2"]);
    }

    #[test]
    fn a_document_moved_outside_neon_is_known_by_its_text() {
        let (dir, vault) = vault();
        vault.create(&np("A.md"), "one").unwrap();
        vault
            .keep_first_private(&np("A.md"), copy("1", "one"))
            .unwrap();
        // Another document that says the same does not have the copy.
        vault.create(&np("Same.md"), "one").unwrap();
        assert!(ids(&vault, "Same.md", "one").is_empty());
        std::fs::remove_file(dir.path().join("Same.md")).unwrap();

        std::fs::rename(dir.path().join("A.md"), dir.path().join("B.md")).unwrap();
        assert_eq!(ids(&vault, "B.md", "one"), ["file:1"]);
        let older = vault.keep_next_private(&np("B.md"), copy("2", "two"), &Revision::of("one"));
        assert_eq!(older.unwrap(), [copy("1", "one")]);
        assert_eq!(ids(&vault, "B.md", "two"), ["file:1", "file:2"]);
    }

    #[test]
    fn a_document_moved_during_its_upload_is_found_by_its_text() {
        let (_dir, vault) = vault();
        vault.create(&np("Work/A.md"), "one").unwrap();
        vault
            .keep_first_private(&np("Inbox/A.md"), copy("1", "one"))
            .unwrap();
        assert_eq!(ids(&vault, "Work/A.md", "one"), ["file:1"]);
    }

    #[test]
    fn a_new_document_does_not_take_over_the_copy_of_one_that_is_gone() {
        let (dir, vault) = vault();
        vault.create(&np("A.md"), "one").unwrap();
        vault
            .keep_first_private(&np("A.md"), copy("1", "one"))
            .unwrap();
        std::fs::remove_file(dir.path().join("A.md")).unwrap();
        vault.create(&np("A.md"), "two").unwrap();
        vault
            .keep_first_private(&np("A.md"), copy("2", "two"))
            .unwrap();
        assert_eq!(ids(&vault, "A.md", "two"), ["file:2"]);
        assert_eq!(vault.private_records().unwrap()[0].page, None);
    }

    #[test]
    fn a_damaged_file_is_not_written_over() {
        let (dir, vault) = vault();
        vault.create(&np("A.md"), "one").unwrap();
        let file = dir.path().join(".neon").join(FILE);
        std::fs::write(&file, "[{").unwrap();
        assert!(
            vault
                .keep_first_private(&np("A.md"), copy("1", "one"))
                .is_err()
        );
        assert!(vault.private_records().is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[{");
    }

    #[test]
    fn a_document_is_sent_without_its_provenance() {
        let (_dir, vault) = vault();
        for (format, body) in [
            (Format::Markdown, "Text.\n"),
            (Format::Typst, "= Text\n"),
            (Format::Html, "<!DOCTYPE html>\n<p>Text</p>\n"),
        ] {
            let asset = NewAsset {
                format,
                title: "A".into(),
                body: body.into(),
                agent: "Claude".into(),
                sources: vec!["Secret plan".into()],
            };
            let (path, _) = vault.publish(&asset).unwrap();
            let note = vault.read(&path).unwrap();
            assert!(note.text.contains("Secret plan"));
            assert_eq!(document(&path, &note.text), body);
        }
        // The owner's own front matter is theirs to send.
        let own = "---\ntags: x\n---\ntext";
        assert_eq!(document(&np("Own.md"), own), own);
    }
}
