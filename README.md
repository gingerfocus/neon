# <img src="./etc/branding/icon.svg" alt="" width="40" align="center"> Neon

A fast, native Markdown vault for researchers who work with AI agents.

Neon is a plain folder of Markdown notes that link to each other with
Obsidian-style `[[wikilinks]]`. Agents attach over MCP, query the notes and
publish what they make to an inbox. You read it, edit it and file it in a
folder.

- **The files are the only state.** No database and no import. Obsidian, git and
  your shell can use the same folder.
- **Nothing is overwritten by surprise.** A write names the revision it was based
  on, and fails if the note has changed since.
- **Agents publish, you decide.** New work lands in `Inbox/`. Moving it to
  a folder of yours is up to you, and links are rewritten when they need to be.

Neon was a code editor written in Zig until v0.1.2. Version 0.2.0 is a rewrite in
Rust; the old editor is kept at the `v0.1.2` tag.

![The inbox, the file tree and an open report](./etc/branding/screenshot.png)

## Install

You need a recent stable Rust. On a Mac, this builds an app and a disk image to
install it from; it needs Apple's Command Line Tools, not Xcode:

```sh
git clone https://github.com/gingerfocus/neon.git && cd neon
packaging/mac.sh
open target/mac/Neon-*.dmg      # drag Neon to Applications
```

The first start asks which folder holds your notes, and Neon opens that one from then
on. Agents get the same one. File › Open Vault… (⌘O) changes it for both, as does
`neon --vault <folder>`. Neon makes an `Inbox` folder there if it has none. The app is
not signed with a Developer ID, so build it on the Mac that will run it: macOS blocks
a downloaded copy.

### Updates

The Mac app looks for a newer release on GitHub when it starts, once a day at most, and
offers it above the window's contents. **Install and Restart** downloads it, checks it,
puts it in place of the old app and opens it; your text is saved first. If anything is
wrong, the old app stays. Neon › Check for Updates… looks right away, and Neon › Check
Every Day turns the daily look off. The request says nothing about you or your notes.

Neon accepts only the disk image for your processor from this repository's releases, and
only if it has the checksum that GitHub lists. Without a Developer ID there is no
signature that proves who built it, so you trust this repository and GitHub.

On Linux (X11 or XWayland), install the GTK 3 and WebKitGTK 4.1 development libraries,
then build and install the tarball and `.desktop` entry (including the `neon://` URL
handler):

```sh
sudo apt install build-essential pkg-config libgtk-3-dev \
  libwebkit2gtk-4.1-dev libsoup-3.0-dev libssl-dev libx11-dev \
  libxcb-render0-dev libxcb-shm0-dev libxkbcommon-dev \
  libxkbcommon-x11-dev libfontconfig-dev libfreetype-dev libasound2-dev
packaging/linux.sh
tar -xzf target/linux/Neon-*-linux-*.tar.gz -C /tmp
/tmp/Neon-*-linux-*/install.sh ~/.local
```

Or build the binaries directly with Cargo:

```sh
cargo install --path crates/app      # neon, the window
cargo install --path crates/mcp      # neon-mcp, for agents
neon
```

On Linux, shortcuts use `Ctrl` instead of `⌘` (`Ctrl+Shift+O` for Open Vault so Vim's `Ctrl+O` keeps jumping back, and `Alt+←`/`Alt+→` for Back/Forward).

| Key | What it does |
|---|---|
| ⌘N | New note; `Folder/Name` puts it in a folder |
| ⇧⌘E | Move between the files and the text |
| ⌘-click or ⌘↩ | Follow a `[[link]]` or web address; a link to no note makes the note |
| `[[` | Complete a note's name |
| ⌃⌘← and ⌃⌘→ | Back and forward |
| ⇧⌘B | Factory |
| ⌘, | Settings |
| ⌘S | Save now; notes also save a second after you stop typing |

In the files, arrow keys or `h` `j` `k` `l` move around, ↩ opens, `r` renames, `n`
makes a note, `⇧N` a folder, and ⌘⌫ moves to the Trash. Drag to move, or right-click.

### Vim keys

The text takes Vim keys. Turn them off with View › Vim Keys; Neon remembers it.

- Motions, counts, operators with text objects, registers, `.`, visual and
  visual-line mode, `/` `?` `*` and `n`.
- `i*` and `a*`, and the same with `_`, take the text between Markdown's marks.
- `gd` follows a link, `ctrl-o` and `ctrl-i` go back and forward, `gj` and `gk` move
  by lines on screen.
- `:w`, `:q`, `:wq`, `:12` and `:%s/old/new/g`, where the pattern is plain text.
- `"+y` and `"+p` use the clipboard; ⌘C and ⌘V work too.

There are no macros, marks, folds or block selection yet.

## Factory

Sign in to Kamio and open **Factory** (⇧⌘B, or Go › Factory) to run your board without a
browser. Cards sit in five lanes: Loaded, Queued, Working, Review and Done. A card shows
its progress, patch, pull request, verification, independent reviews (which you can
settle), checkpoints, attachments, reports with their revisions and
citations, context pack, timeline and messages. The organization page has members,
invitations, agent seats, your optional Boat key and the verification lab.

**Graph** (`g`) shows the reports and notes and what they cite. Shapes tell reports, notes,
accepted syntheses and missing names apart, and each line's head says whether it supports,
challenges or depends. A dashed line with a dot no longer holds for certain. A synthesis
stands for the files it sums up until you unfold it. Click a node to read it beside the
graph, double-click to see only what is near it, drag or scroll to look around.

The page follows Kamio's change feed while it is on screen, and Neon asks Kamio for
nothing about Factory while it is closed.

| Key | What it does |
|---|---|
| Arrows or `h` `j` `k` `l` | Move between cards and lanes |
| ↩ | Open the card |
| `q`, ⇧Q | Queue (or send back), run next |
| `b`, `d` | Back to Loaded, mark Done |
| `n`, `/`, `o` | New card, filter, organization |
| ⌘⌫ | Remove the card |
| `y`, `s`, `a`, `m` | On a card: copy its link, save it to the Inbox, attach a note, write a message |
| `r`, Esc | Read again, back |

| Key on the graph | What it does |
|---|---|
| Arrows or `h` `j` `k` `l`, ⇧ | Go to the next node, move the picture |
| ↩, `f`, `e` | Read it, focus on it, unfold a synthesis |
| `1` `2` `3` | How many links away the focus reaches |
| `/`, `+` `-` `0` | Find a name, zoom, fit |
| `y`, `s`, `g` | Copy its link, save it to the Inbox, back to the board |

The vault and the board connect. **File Factory Card** on a note starts a card from its
text, **Attach to Factory Card…** adds it to one, and a card or report saves to the
Inbox. `neon://factory`, `neon://factory/cards/<id>` and
`neon://factory/graph?note=<id>&rev=<n>` open from a note or from outside Neon. Agents on `neon-mcp` can list and read cards, message them and file new ones, which
stay in Loaded until you queue them.

## Appearance and syntax highlighting

Neon shares [Kamio’s orange palette](./etc/branding/) in both themes.
The editor highlights Markdown headings, lists, links, emphasis and code.
A fenced block tagged `typ` or `typst` uses the same highlighting as a
`.typ` file, and one tagged `tex` or `latex` the same as a `.tex` file.

## Settings

Open **Settings** in the sidebar, or press ⌘, to choose the theme and to copy the command
that connects an agent. Neon has a light and a dark theme, and follows your computer until
you choose one.

## Web pages

A vault can hold `.html` documents too, for work that needs charts or interaction.
Each opens in a window of its own, drawn by the system's web view. The web view starts
with the window and ends with it, so pages cost no memory while none is open.

A page may come from an agent, so it is kept apart: its own scripts and styles run,
but it cannot use the network, read your files or store anything. Links to the web ask
before they open in your browser. Write a link to a page as `[[Report.html]]`.

Publish, above the page, puts it on [Kamio](https://kamio.ink) and shows its address.
That makes it public: anyone with the link can read it. Neon remembers the address, in
`.neon/published.json` in the vault, also when you move or rename the page in Neon. A
changed page gets a new address; Take Down removes every version. The first time, Neon asks for a login token from your Kamio account; it keeps only the
session that gives, in the file the `kamio` command uses, so signing in with either is
enough. The comment that names the agent and its sources is not sent. You can also publish HTML pages to Kamio and manage Kamio Links bookmarks through
`neon-mcp`'s `kamio_*` tools, or open Kamio directly from the sidebar.

### Private copies

While you are signed in to Kamio, what an agent puts in the inbox is also uploaded there
as a private file: only you can open it, signed in. It never becomes public that way;
only Publish does that. This goes for Markdown and Typst too, and for nothing that was in
the inbox before and nothing you write yourself. Sign out of Kamio to keep new work on
this computer.

The note is saved in the vault first. If Kamio is offline, full or refuses it, the agent is
told that it is only on this computer, and why. An agent's update uploads the new version
and then deletes the old copy. Your own edits are not uploaded. Kamio takes up to 1 MiB per
file, does not run a page's scripts in a private copy, so interactive charts stay empty
there, and adds text files of paid accounts to your own private search. The agent's name
and sources at the top of the note are not sent.

Neon remembers the copies in `.neon/private.json`, also when you move or rename a note.
Filing a note keeps its copy. Deleting a note in Neon deletes its copy from Kamio too. If
that fails, for example when Kamio is offline, Neon says so and the copy stays under
**Private copies** in Publications, where you can delete it later.

### Publications

Open **Publications** in the sidebar to check every inbox item against your Kamio
uploads. You can publish an HTML page, open or copy a public link, and remove
one upload at a time. **Private on Kamio** means that only you can open it there.
**Local only** means it is not on Kamio. **Changed** means an older version
is still online. **Missing on Kamio** means none of the saved addresses appear
in this account. **Refresh** checks again, including uploads made outside Neon.
Removing an upload leaves local files intact. Another copy may keep the URL live.

Web pages, PDFs, Typst previews, and the Kamio tab work on macOS (WKWebView) and Linux
(WebKitGTK on X11 or XWayland).

## Typst

A `.typ` file opens with highlighting for markup, code and math. **Preview**
shows the typeset document and follows each change you or an agent saves.
If Typst finds a mistake, Neon shows the error and line number above the
last good version. Agents can publish Typst too. Link to it with `[[Paper.typ]]`.

The preview renders the document as a PDF. A document can use other files in the vault,
but nothing outside it.

Packages such as `@preview/cetz:0.4.2` work as they do with the `typst` command. Neon looks
in the same folders, so your own `@local` packages work and nothing is downloaded twice, and
fetches a missing `@preview` package from packages.typst.org. A package reads only its own
files.

## LaTeX

A `.tex` file opens with highlighting, and **Preview** shows it as a PDF that follows each
change. A mistake is shown above the last good version, with its line. Link to it as
`[[Paper.tex]]`.

Neon brings no TeX of its own, which would be many times larger than Neon. It uses what is
on your Mac: `latexmk`, which comes with MacTeX and TinyTeX, or else
[Tectonic](https://tectonic-typesetting.github.io), one small program that fetches the
packages a document needs:

```sh
brew install tectonic
```

With `latexmk`, a comment at the top chooses the engine: `% !TEX program = xelatex` or
`lualatex`. Bibliographies and `\input` work. TeX runs in a macOS sandbox, so a document
cannot read your files outside the vault, run other programs through `\write18`, or change
the vault. What TeX writes goes to a temporary folder. Agents cannot publish LaTeX yet, but
can read it.

## PDFs

PDFs in the vault are listed with the notes. One opens in a window like a web page's,
where WebKit draws it. Link to it as `[[Paper.pdf]]`; moving or renaming it in Neon
keeps those links working. Search and agents find a PDF by its name only: Neon does
not read the text inside, and gives an agent the file's path instead.

## Folders

| Folder | What it holds |
|---|---|
| `Inbox/` | Work that agents published and you have not filed yet |
| Anywhere else | Your notes, however you like to keep them |

An agent's document is a normal note. Its front matter says who made it, when, and
which notes it was based on. In a web page or a Typst document, a comment at the top
says the same.

## Connect an agent

```sh
claude mcp add neon -- neon-mcp
```

The Mac app has `neon-mcp` inside it. **Settings** shows the command with the right
path and a button to copy it.

Any MCP client that starts a local server over stdio works the same way. The
server uses the vault you chose in Neon, and follows when you open another.

### From another computer

`neon-mcp` can also serve HTTP, so agents on another machine use this vault with no
copy of it. It is off unless you start it, listens only on this computer, and stops
when you quit it. [Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve)
carries it to your tailnet with HTTPS.

On the computer with the vault, with its own tailnet name in place of `mac.example.ts.net`:

```sh
/Applications/Neon.app/Contents/MacOS/neon-mcp --http 8737 --allow-host mac.example.ts.net
```

Leave that running and, once, in another terminal:

```sh
/Applications/Tailscale.app/Contents/MacOS/Tailscale serve --bg 8737
```

Serve keeps that setting after a restart; `serve --https=443 off` ends it. The first time,
it may ask you to turn on HTTPS for the tailnet. Do not use `funnel`, which would put the
server on the internet.

The first start makes a token in `mcp-token`, beside Neon's settings:
`~/Library/Application Support/Neon` on a Mac, `~/.config/neon` on Linux. Every request must
carry it. On the computer with the agents, copy it over SSH and put it in the environment
the agents start with:

```sh
(umask 077; mkdir -p ~/.config/neon
 ssh mac.example.ts.net 'cat "Library/Application Support/Neon/mcp-token"' > ~/.config/neon/remote-token)
export NEON_MCP_TOKEN="$(cat ~/.config/neon/remote-token)"   # also in your shell's profile
```

Then add the server to each client. The single quotes keep the token itself out of the
client's settings:

```sh
claude mcp add --scope user --transport http neon https://mac.example.ts.net/mcp \
  --header 'Authorization: Bearer ${NEON_MCP_TOKEN}'
codex mcp add neon --url https://mac.example.ts.net/mcp --bearer-token-env-var NEON_MCP_TOKEN
```

In T3 Code, add an MCP server with that URL and an `Authorization` header of
`Bearer ${NEON_MCP_TOKEN}`. Its agents get the server from T3 Code, so they need no entry of
their own.

Whoever has the token can do all that the tools can: read every note, write to the inbox, and
use your Kamio account if you are signed in, which includes making a page public. To replace
it, delete `mcp-token` and start `neon-mcp` again. A request must also be addressed to this
computer or to a name given with `--allow-host`, and one from a web page elsewhere is refused.

### Tools

| Tool | What it does |
|---|---|
| `search` | Finds notes containing every word |
| `read` | Returns a note and its revision |
| `links` | Shows links out, links in, and links that lead nowhere |
| `list` | Shows the inbox and the folders |
| `publish` | Puts a new document in the inbox, as Markdown, Typst or a web page, and a private copy on Kamio if you are signed in |
| `update` | Replaces the body of a document an agent published, and its private copy |

## Skills

Open **Skills** in the sidebar to keep your agents' skills in one folder, in the vault or
anywhere else. Each skill is a folder with a `SKILL.md`. **Turn On** links it into the
places where the agents on this computer look, so there is one copy to edit:

| Agent | Folder |
|---|---|
| Claude Code | `~/.claude/skills` |
| Codex | `~/.codex/skills` |
| OpenCode | `~/.config/opencode/skills` |
| Gemini | `~/.gemini/config/skills` |
| Others | `~/.agents/skills` |

A skill with `disable-model-invocation: true` goes only to Claude Code and Codex, which
leave it to you to start. Neon removes only links that lead to your skills, and never
replaces what is already there. The links are symbolic links, and nothing else records
them, so you can also make or delete them yourself.

### Deploy to other machines

Under **Skills → Deploy to machines**, add an SSH alias (for example `vps`) or
`user@hostname`. Neon remembers destinations between launches. SSH uses the config,
keys and known hosts of the computer running Neon. First connect using `ssh vps`
in a terminal to set up access; deployments do not prompt for passwords or host keys.
The source computer needs OpenSSH; destinations need Python 3 and a Unix home folder.

**Deploy Skills** copies every skill from the selected folder, including supporting
files and executable scripts, then links them for agents installed on the destination.
Manual-only skills still go only to Claude Code and Codex. Invalid skills, symbolic
links and special files in a skill stop deployment with an error. Local **Turn On** and
**Turn Off** continue to use the original skill folders directly.

**Choose AGENT.md…** selects a shared instructions file (an existing `AGENTS.md` works
too). **Deploy AGENT.md** installs it on this computer or the selected remote machine,
using each installed agent's global instructions filename:

| Agent | Instructions |
|---|---|
| Claude Code | `~/.claude/CLAUDE.md` |
| Codex | `~/.codex/AGENTS.md` |
| OpenCode | `~/.config/opencode/AGENTS.md` |
| Gemini | `~/.gemini/GEMINI.md` |
| Others | `~/.agents/AGENTS.md` |

Copies live under `~/.local/share/neon/deployed/`, separately for each source folder
or instructions file. Deploy again after edits to update those copies, including
removing supporting files that disappeared from a skill. Existing files and links
from other sources are left intact: a conflict stops deployment before updating any
copies. Resolve the conflicting path yourself, then retry. **Forget** removes a
machine from the list; it leaves its deployed files in place. Deleted skills are not
automatically removed from destinations.

## Layout

| Crate | What it is |
|---|---|
| `crates/vault` | Notes on disk, wikilinks, backlinks, search, moves and the inbox |
| `crates/kamio` | Signing in to Kamio, publishing a page there and keeping private copies |
| `crates/typst` | Turning a Typst document into a PDF |
| `crates/latex` | Turning a LaTeX document into a PDF with the TeX on this computer |
| `crates/mcp` | `neon-mcp`, the MCP server |
| `crates/app` | `neon`, the window |

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
NEON_PICTURES=/tmp/neon cargo test -p neon --test pictures   # draw the window to PNGs
```

### Releasing

Set the version in `Cargo.toml`, then build the disk image and attach it to the release.
The tag must be `v` and the version, and the image must keep its name, or the app will not
offer it. One image serves one kind of processor.

```sh
packaging/mac.sh
gh release create v0.3.0 target/mac/Neon-0.3.0-arm64.dmg
```
