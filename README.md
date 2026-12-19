# Neon
![Neon Banner Logo](./etc/branding/logo.jpg)

A fast, native Markdown vault for researchers who work with AI agents.

Neon is a plain folder of Markdown notes that link to each other with
Obsidian-style `[[wikilinks]]`. Agents attach over MCP, query the notes and
publish what they make to an inbox. You read it, edit it and file it in a
project.

- **The files are the only state.** No database and no import. Obsidian, git and
  your shell can use the same folder.
- **Nothing is overwritten by surprise.** A write names the revision it was based
  on, and fails if the note has changed since.
- **Agents publish, you decide.** New work lands in `Inbox/`. Moving it to
  `Projects/<name>/` is yours to do, and links keep working when you do.

Neon was a code editor written in Zig until v0.1.2. Version 0.2.0 is a rewrite in
Rust; the old editor is kept at the `v0.1.2` tag.

## Layout

| Crate | What it is |
|---|---|
| `crates/vault` | Notes on disk, wikilinks, backlinks and search |

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```
