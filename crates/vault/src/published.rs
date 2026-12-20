//! Remembers where on the web the vault's pages were published.

use std::{
    fs,
    io::{self, ErrorKind},
};

use serde_json::{Value, json};

use crate::{
    NotePath, PrivateCopy, Result, Revision, Vault,
    vault::{io_at, refuse_symlink},
};

const FILE: &str = "published.json";

/// Where one version of a page is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    /// What the server calls it.
    pub name: String,
    pub url: String,
    /// The text that was sent.
    pub text: Revision,
}

/// An address and the page it belongs to. The page is `None` once it is deleted:
/// the address still works, but a new page with the same path is not that page.
pub struct Record {
    pub page: Option<NotePath>,
    pub address: Address,
}

impl Record {
    /// Prefer the page's history. Fall back to matching content for moves outside Neon.
    pub fn for_page<'a>(records: &'a [Self], page: &NotePath, text: &Revision) -> Vec<&'a Address> {
        let mut known: Vec<_> = records
            .iter()
            .filter(|record| record.page.as_ref() == Some(page))
            .map(|record| &record.address)
            .collect();
        if known.is_empty()
            && let Some(same) = records.iter().find(|r| r.address.text == *text)
        {
            known.push(&same.address);
        }
        known
    }
}

impl Vault {
    /// Where this page was published, oldest first. A page that Neon did not see
    /// move is known by its text.
    pub fn addresses(&self, page: &NotePath, text: &Revision) -> Result<Vec<Address>> {
        Ok(Record::for_page(&self.publications()?, page, text)
            .into_iter()
            .cloned()
            .collect())
    }

    /// Remembers a new address as the page's latest.
    pub fn keep_address(&self, page: &NotePath, address: Address) -> Result<()> {
        self.change_records(|records| {
            records.retain(|record| {
                record.address.name != address.name
                    || record.page.as_ref().is_some_and(|other| other != page)
            });
            records.push(Record {
                page: Some(page.clone()),
                address,
            });
        })
    }

    /// Forgets an address that no longer works, for every page that had it.
    pub fn drop_address(&self, name: &str) -> Result<()> {
        self.change_records(|records| records.retain(|record| record.address.name != name))
    }

    /// Keeps the addresses and private copies of deleted pages apart from any new page
    /// at their paths. Returns the private copies of those pages, for the caller to
    /// delete from Kamio: they stay remembered until [`Vault::drop_private`]. They are
    /// returned also when the public addresses could not be changed, with that error.
    pub fn pages_deleted(
        &self,
        deleted: impl Fn(&NotePath) -> bool,
    ) -> (Vec<PrivateCopy>, Result<()>) {
        let _lock = match self.lock() {
            Ok(lock) => lock,
            Err(error) => return (Vec::new(), Err(error)),
        };
        let mut copies = Vec::new();
        let private = self.change_private_locked(|records| {
            for record in records {
                if record.page.take_if(|page| deleted(page)).is_some() {
                    copies.push(record.copy.clone());
                }
            }
        });
        let public = self.change_records_locked(|records| {
            for record in records {
                record.page.take_if(|page| deleted(page));
            }
        });
        (copies, private.and(public))
    }

    /// Follows pages that moved, old path then new. The caller must hold the lock.
    pub(crate) fn pages_moved_locked(&self, moved: &[(NotePath, NotePath)]) -> Result<()> {
        self.follow_locked(|known| {
            let Some(page) = known else { return };
            if let Some((_, to)) = moved.iter().find(|(from, _)| from == page) {
                *known = Some(to.clone());
            } else if moved.iter().any(|(_, to)| to == page) {
                // The page that was there is gone, or nothing could move there.
                *known = None;
            }
        })
    }

    /// Changes the page of every record of both kinds. One damaged file does not keep
    /// the other from being changed.
    fn follow_locked(&self, change: impl Fn(&mut Option<NotePath>)) -> Result<()> {
        let public = self.change_records_locked(|records| {
            records
                .iter_mut()
                .for_each(|record| change(&mut record.page));
        });
        let private = self.change_private_locked(|records| {
            records
                .iter_mut()
                .for_each(|record| change(&mut record.page));
        });
        public.and(private)
    }

    fn change_records(&self, change: impl FnOnce(&mut Vec<Record>)) -> Result<()> {
        let _lock = self.lock()?;
        self.change_records_locked(change)
    }

    fn change_records_locked(&self, change: impl FnOnce(&mut Vec<Record>)) -> Result<()> {
        self.change_records_in(FILE, from_json, to_json, change)
    }

    /// All saved publications, including those whose source was deleted.
    pub fn publications(&self) -> Result<Vec<Record>> {
        self.read_records(FILE, from_json)
    }

    /// Changes a list of records in `.neon`. The caller must hold the lock.
    pub(crate) fn change_records_in<T>(
        &self,
        file: &str,
        from_json: impl Fn(&Value) -> Option<T>,
        to_json: impl Fn(&[T]) -> Value,
        change: impl FnOnce(&mut Vec<T>),
    ) -> Result<()> {
        let mut records = self.read_records(file, from_json)?;
        let before = to_json(&records);
        change(&mut records);
        let after = to_json(&records);
        if before == after {
            return Ok(());
        }
        self.write_hidden(file, &format!("{after:#}\n"))
    }

    /// Reads a list of records in `.neon`. One that was never written is empty.
    pub(crate) fn read_records<T>(
        &self,
        file: &str,
        from_json: impl Fn(&Value) -> Option<T>,
    ) -> Result<Vec<T>> {
        let dir = self.root().join(".neon");
        refuse_symlink(&dir)?;
        let file = dir.join(file);
        refuse_symlink(&file)?;
        let bytes = match fs::read(&file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io_at(&file)(error)),
        };
        // A damaged file is an error, so that it is never written over.
        serde_json::from_slice::<Value>(&bytes)
            .ok()
            .as_ref()
            .and_then(Value::as_array)
            .and_then(|records| records.iter().map(&from_json).collect())
            .ok_or_else(|| io_at(&file)(io::Error::from(ErrorKind::InvalidData)))
    }
}

fn to_json(records: &[Record]) -> Value {
    let record = |record: &Record| {
        json!({
            "page": page_json(record.page.as_ref()),
            "name": record.address.name,
            "url": record.address.url,
            "sha256": record.address.text.as_str(),
        })
    };
    records.iter().map(record).collect()
}

fn from_json(value: &Value) -> Option<Record> {
    let text = |key| value.get(key).and_then(Value::as_str);
    Some(Record {
        page: page_from(value)?,
        address: Address {
            name: text("name")?.to_owned(),
            // The app opens it, so it must lead to https or a loopback Kamio server.
            url: text("url").filter(|url| allowed_url(url))?.to_owned(),
            text: Revision::from_hex(text("sha256")?),
        },
    })
}

pub(crate) fn page_json(page: Option<&NotePath>) -> Value {
    page.map(NotePath::as_str).into()
}

/// The page a record is of, or `None` if the record is damaged.
pub(crate) fn page_from(record: &Value) -> Option<Option<NotePath>> {
    Some(match record.get("page")? {
        Value::Null => None,
        page => Some(NotePath::new(page.as_str()?).ok()?),
    })
}

fn allowed_url(url: &str) -> bool {
    url.starts_with("https://")
        || url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://127.0.0.1/")
        || url.starts_with("http://localhost:")
        || url.starts_with("http://localhost/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FolderPath;

    fn np(path: &str) -> NotePath {
        NotePath::new(path).unwrap()
    }

    fn address(text: &str) -> Address {
        Address {
            name: format!("{text}.html"),
            url: format!("https://kamio.ink/blob/{text}.html"),
            text: Revision::of(text),
        }
    }

    fn names(vault: &Vault, page: &str, text: &str) -> Vec<String> {
        let found = vault.addresses(&np(page), &Revision::of(text)).unwrap();
        found.into_iter().map(|address| address.name).collect()
    }

    #[test]
    fn addresses_follow_a_page_and_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        vault.create(&np("Inbox/A.html"), "now").unwrap();
        for text in ["one", "two", "one"] {
            vault
                .keep_address(&np("Inbox/A.html"), address(text))
                .unwrap();
        }
        vault
            .move_note(&np("Inbox/A.html"), &np("Work/B.html"))
            .unwrap();
        let (from, to) = (FolderPath::new("Work"), FolderPath::new("Done"));
        vault.move_folder(&from.unwrap(), &to.unwrap()).unwrap();
        assert_eq!(
            names(&vault, "Done/B.html", "now"),
            ["two.html", "one.html"]
        );
        assert!(names(&vault, "Inbox/A.html", "now").is_empty());
        // Moved by something else, it is known by its text.
        assert_eq!(names(&vault, "C.html", "two"), ["two.html"]);

        vault.drop_address("two.html").unwrap();
        assert_eq!(names(&vault, "Done/B.html", "now"), ["one.html"]);
    }

    #[test]
    fn a_new_page_does_not_get_the_addresses_of_a_deleted_one() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        let (page, other) = (np("A.html"), np("B.html"));
        vault.keep_address(&page, address("one")).unwrap();
        vault.pages_deleted(|path| *path == page).1.unwrap();
        assert!(names(&vault, "A.html", "new").is_empty());
        assert_eq!(names(&vault, "A.html", "one"), ["one.html"]);

        // Nor does a page that moves to where one was deleted outside Neon.
        vault.keep_address(&page, address("two")).unwrap();
        vault.create(&other, "new").unwrap();
        vault.move_note(&other, &page).unwrap();
        assert!(names(&vault, "A.html", "new").is_empty());
    }

    #[test]
    fn a_damaged_file_is_not_written_over_and_does_not_stop_a_move() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        vault.create(&np("A.html"), "one").unwrap();
        let file = dir.path().join(".neon").join(FILE);
        for bad in [
            "[{",
            r#"[{"page":"A.html","name":"a","url":"file:///etc","sha256":""}]"#,
        ] {
            fs::write(&file, bad).unwrap();
            assert!(vault.keep_address(&np("A.html"), address("one")).is_err());
            assert!(
                vault
                    .addresses(&np("A.html"), &Revision::of("one"))
                    .is_err()
            );
            assert_eq!(fs::read_to_string(&file).unwrap(), bad);
        }
        vault.move_note(&np("A.html"), &np("B.html")).unwrap();
    }
}
