use std::{fs, os::unix::fs::symlink};

use neon_vault::{Index, NotePath, Resolution, Vault};

fn path(text: &str) -> NotePath {
    NotePath::new(text).unwrap()
}

#[test]
fn an_index_reads_the_notes_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::open(dir.path()).unwrap();
    vault
        .create(&path("Inbox/Report.md"), "See [[Kamio]] and [[Nowhere]].\n")
        .unwrap();
    vault
        .create(&path("Projects/Neon/Kamio.md"), "# Kamio\n")
        .unwrap();
    fs::write(dir.path().join("Binary.md"), [0xff, 0xfe]).unwrap();
    fs::write(dir.path().join("photo.png"), "not a note").unwrap();
    symlink(
        dir.path().join("Inbox/Report.md"),
        dir.path().join("Alias.md"),
    )
    .unwrap();

    let index = Index::build(&vault).unwrap();

    let names: Vec<_> = index.notes().iter().map(|n| n.path.as_str()).collect();
    assert_eq!(names, ["Inbox/Report.md", "Projects/Neon/Kamio.md"]);
    let out = index.outgoing(&path("Inbox/Report.md"));
    assert_eq!(
        out[0].resolution,
        Resolution::Found(path("Projects/Neon/Kamio.md"))
    );
    assert_eq!(out[1].resolution, Resolution::Missing);
    let back = index.backlinks(&path("Projects/Neon/Kamio.md"));
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].from, path("Inbox/Report.md"));
}

#[test]
fn links_by_name_survive_a_move_between_folders() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::open(dir.path()).unwrap();
    vault.create(&path("Home.md"), "[[Report]]\n").unwrap();
    vault.create(&path("Inbox/Report.md"), "text\n").unwrap();
    let moved = path("Projects/Neon/Report.md");
    vault.rename(&path("Inbox/Report.md"), &moved).unwrap();

    let index = Index::build(&vault).unwrap();

    assert_eq!(index.resolve("Report"), Resolution::Found(moved.clone()));
    assert_eq!(index.backlinks(&moved).len(), 1);
}
