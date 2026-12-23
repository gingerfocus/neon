//! Skills for agents: one folder that holds them, and links to them from the
//! places where agents look.
//!
//! A skill is a folder with a `SKILL.md`. The links on disk are the only state, so
//! nothing has to be kept in step with them. Only links that lead to a skill in the
//! folder are ever removed, and nothing is ever replaced.

use std::{
    fmt::Write as _,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

/// What a skill's folder must hold.
pub const FILE: &str = "SKILL.md";

/// A program that reads skills.
struct Agent {
    name: &'static str,
    /// Where it looks, in the home folder. It is only there if the folder above
    /// `skills` is, except for the shared one.
    folder: &'static str,
    /// Whether it leaves a skill marked `disable-model-invocation: true` to the
    /// person. The others would start it on their own.
    manual: bool,
}

const AGENTS: [Agent; 5] = [
    Agent {
        name: "Claude Code",
        folder: ".claude/skills",
        manual: true,
    },
    Agent {
        name: "Codex",
        folder: ".codex/skills",
        manual: true,
    },
    Agent {
        name: "OpenCode",
        folder: ".config/opencode/skills",
        manual: false,
    },
    Agent {
        name: "Gemini",
        folder: ".gemini/config/skills",
        manual: false,
    },
    Agent {
        name: "other agents",
        folder: SHARED,
        manual: false,
    },
];

/// The folder that no single agent owns.
const SHARED: &str = ".agents/skills";

impl Agent {
    fn is_here(&self, home: &Path) -> bool {
        // `.gemini/config` may not be there yet when `.gemini` is.
        let own = match self.folder.strip_prefix(".config/") {
            Some(rest) => Path::new(".config").join(first(rest)),
            None => first(self.folder).into(),
        };
        self.folder == SHARED || home.join(own).is_dir()
    }
}

fn first(path: &str) -> &str {
    path.split('/').next().unwrap_or(path)
}

/// A skill, as it is on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    /// The name of its folder.
    pub name: String,
    pub description: String,
    /// Only a person starts it.
    pub manual: bool,
    /// Why agents may not take it.
    pub problem: Option<String>,
    /// The agents that have it.
    pub linked: Vec<&'static str>,
    /// The agents on this computer that could have it and do not.
    pub missing: Vec<&'static str>,
    /// Paths where a link belongs but something else is.
    pub taken: Vec<PathBuf>,
    /// It is linked for an agent that would start it on its own.
    pub misplaced: bool,
}

impl Skill {
    /// Whether linking would change something.
    pub fn can_link(&self) -> bool {
        !self.missing.is_empty() || self.misplaced
    }
}

/// What is at the place of a link.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Empty,
    Linked,
    Taken,
}

/// The folder of skills and the home folder that gets the links.
#[derive(Clone, Debug)]
pub struct Skills {
    folder: PathBuf,
    home: PathBuf,
}

impl Skills {
    pub fn open(folder: &Path, home: &Path) -> io::Result<Self> {
        Ok(Self {
            folder: folder.canonicalize()?,
            home: home.to_path_buf(),
        })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The file that describes a skill.
    pub fn file(&self, name: &str) -> PathBuf {
        self.folder.join(name).join(FILE)
    }

    /// Every skill in the folder, by name.
    pub fn list(&self) -> io::Result<Vec<Skill>> {
        let mut skills = Vec::new();
        for entry in fs::read_dir(&self.folder)? {
            // Agents could not use a name that is not text either.
            let Ok(name) = entry?.file_name().into_string() else {
                continue;
            };
            if !name.starts_with('.') && self.file(&name).is_file() {
                skills.push(self.skill(name));
            }
        }
        skills.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(skills)
    }

    fn skill(&self, name: String) -> Skill {
        let text = fs::read_to_string(self.file(&name));
        let front = text.as_deref().map(front_matter).unwrap_or_default();
        let description = value(front, "description").unwrap_or_default();
        let manual = value(front, "disable-model-invocation").as_deref() == Some("true");
        let problem = match (&text, value(front, "name")) {
            (Err(error), _) => Some(format!("Cannot read {FILE}: {error}")),
            (Ok(_), None) => Some(format!("{FILE} gives no name")),
            (Ok(_), Some(other)) if other != name => {
                Some(format!("{FILE} gives the name “{other}”"))
            }
            (Ok(_), _) if description.is_empty() => Some(format!("{FILE} gives no description")),
            _ => None,
        };
        let mut skill = Skill {
            name,
            description,
            manual,
            problem,
            linked: Vec::new(),
            missing: Vec::new(),
            taken: Vec::new(),
            misplaced: false,
        };
        for agent in &AGENTS {
            let at = self.home.join(agent.folder).join(&skill.name);
            let wanted = agent.manual || !manual;
            match self.place(&at, &skill.name) {
                Place::Linked if wanted => skill.linked.push(agent.name),
                Place::Linked => skill.misplaced = true,
                Place::Empty if wanted && agent.is_here(&self.home) => {
                    skill.missing.push(agent.name);
                }
                Place::Taken if wanted => skill.taken.push(at),
                _ => {}
            }
        }
        skill
    }

    fn place(&self, at: &Path, name: &str) -> Place {
        let Ok(found) = fs::symlink_metadata(at) else {
            return Place::Empty;
        };
        let skill = self.folder.join(name);
        let leads_here = fs::read_link(at).is_ok_and(|to| to == skill)
            || at
                .canonicalize()
                .is_ok_and(|to| skill.canonicalize().is_ok_and(|skill| skill == to));
        if found.is_symlink() && leads_here {
            Place::Linked
        } else {
            Place::Taken
        }
    }

    /// Links a skill for every agent on this computer that should have it, and
    /// takes it from those that should not. Leaves anything else that is there.
    pub fn link(&self, name: &str) -> io::Result<()> {
        let skill = self.known(name)?;
        for agent in &AGENTS {
            let folder = self.home.join(agent.folder);
            let at = folder.join(name);
            let wanted = agent.manual || !skill.manual;
            match self.place(&at, name) {
                Place::Linked if !wanted => fs::remove_file(&at)?,
                Place::Empty if wanted && agent.is_here(&self.home) => {
                    fs::create_dir_all(&folder)?;
                    symlink(&self.folder.join(name), &at)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Takes a skill from every agent. The skill itself stays.
    pub fn unlink(&self, name: &str) -> io::Result<()> {
        for agent in &AGENTS {
            let at = self.home.join(agent.folder).join(name);
            if self.place(&at, name) == Place::Linked {
                fs::remove_file(at)?;
            }
        }
        Ok(())
    }

    fn known(&self, name: &str) -> io::Result<Skill> {
        if self.file(name).is_file() {
            Ok(self.skill(name.to_owned()))
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("there is no skill “{name}”"),
            ))
        }
    }

    /// Links to skills that are no longer in the folder.
    pub fn leftovers(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for agent in &AGENTS {
            let Ok(entries) = fs::read_dir(self.home.join(agent.folder)) else {
                continue;
            };
            found.extend(
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|at| self.is_leftover(at)),
            );
        }
        found.sort();
        found
    }

    fn is_leftover(&self, at: &Path) -> bool {
        fs::read_link(at)
            .is_ok_and(|to| to.parent() == Some(self.folder.as_path()) && !to.join(FILE).exists())
    }

    pub fn remove_leftovers(&self) -> io::Result<()> {
        self.leftovers().iter().try_for_each(fs::remove_file)
    }

    /// Writes the start of a new skill and returns its file.
    pub fn create(&self, name: &str) -> io::Result<PathBuf> {
        if !is_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a skill's name has only small letters, digits and single hyphens, 64 at most",
            ));
        }
        // Fails if there is one, whatever it holds.
        fs::create_dir(self.folder.join(name))?;
        let file = self.file(name);
        let mut title = name.replace('-', " ");
        if let Some(start) = title.get_mut(..1) {
            start.make_ascii_uppercase();
        }
        let mut text = String::new();
        let _ = write!(
            text,
            "---\nname: {name}\ndescription: Say here when an agent should use this skill.\n---\n\n\
             # {title}\n\nSay here what the agent should do.\n"
        );
        fs::File::create_new(&file)?.write_all(text.as_bytes())?;
        Ok(file)
    }
}

/// The rule that agents share for names.
pub(crate) fn is_name(name: &str) -> bool {
    name.len() <= 64
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

#[cfg(unix)]
fn symlink(to: &Path, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(to, at)
}

#[cfg(windows)]
fn symlink(to: &Path, at: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_dir(to, at)
}

/// The lines between the `---` at the top and the next one.
fn front_matter(text: &str) -> &str {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return "";
    };
    rest.split_once("\n---").map_or("", |(front, _)| front)
}

/// The text of a key, on its line or in the indented lines below it.
fn value(front: &str, key: &str) -> Option<String> {
    let mut lines = front.lines();
    let first = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))?;
    let first = first.trim();
    let mut parts = Vec::new();
    if !first.starts_with(['>', '|']) {
        parts.push(first);
    }
    parts.extend(
        lines
            .take_while(|line| line.is_empty() || line.starts_with([' ', '\t']))
            .map(str::trim)
            .filter(|line| !line.is_empty()),
    );
    let text = parts.join(" ");
    let quoted = ['"', '\'']
        .iter()
        .find_map(|&mark| text.strip_prefix(mark)?.strip_suffix(mark));
    Some(quoted.unwrap_or(&text).to_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use tempfile::TempDir;

    use super::*;

    /// A home folder with Claude Code and Codex, and an empty folder of skills.
    fn setup() -> (TempDir, Skills) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        for folder in ["home/.claude", "home/.codex", "skills"] {
            fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        let skills = Skills::open(&dir.path().join("skills"), &home).unwrap();
        (dir, skills)
    }

    fn add(skills: &Skills, name: &str, more: &str) {
        fs::create_dir(skills.folder().join(name)).unwrap();
        let text = format!("---\nname: {name}\ndescription: Does it.\n{more}---\n\nText.\n");
        fs::write(skills.file(name), text).unwrap();
    }

    fn only(skills: &Skills) -> Skill {
        let mut list = skills.list().unwrap();
        assert_eq!(list.len(), 1, "{list:?}");
        list.remove(0)
    }

    #[test]
    fn a_skill_is_linked_for_the_agents_that_are_here_and_taken_back() {
        let (dir, skills) = setup();
        add(&skills, "tidy", "");
        fs::create_dir(skills.folder().join("notes")).unwrap();
        fs::write(skills.folder().join("README.md"), "").unwrap();
        let skill = only(&skills);
        assert_eq!(skill.missing, ["Claude Code", "Codex", "other agents"]);
        assert!(skill.linked.is_empty() && skill.problem.is_none());

        skills.link("tidy").unwrap();
        let skill = only(&skills);
        assert_eq!(skill.linked, ["Claude Code", "Codex", "other agents"]);
        assert!(!skill.can_link());
        let home = dir.path().join("home");
        for folder in [".claude", ".codex", ".agents"] {
            let file = home.join(folder).join("skills/tidy").join(FILE);
            assert!(fs::read_to_string(file).unwrap().contains("Does it."));
        }
        assert!(!home.join(".gemini").exists() && !home.join(".config").exists());

        // An agent installed later can be added.
        fs::create_dir_all(home.join(".config/opencode")).unwrap();
        assert_eq!(only(&skills).missing, ["OpenCode"]);
        skills.link("tidy").unwrap();
        assert!(home.join(".config/opencode/skills/tidy").is_symlink());

        skills.unlink("tidy").unwrap();
        assert!(only(&skills).linked.is_empty());
        assert!(skills.file("tidy").is_file());
    }

    #[test]
    fn what_is_already_there_is_neither_replaced_nor_removed() {
        let (dir, skills) = setup();
        add(&skills, "tidy", "");
        let claude = dir.path().join("home/.claude/skills");
        let codex = dir.path().join("home/.codex/skills");
        fs::create_dir_all(claude.join("tidy")).unwrap();
        fs::write(claude.join("tidy").join(FILE), "mine").unwrap();
        fs::create_dir_all(&codex).unwrap();
        symlink(dir.path(), &codex.join("tidy")).unwrap();

        skills.link("tidy").unwrap();
        let skill = only(&skills);
        assert_eq!(skill.linked, ["other agents"]);
        assert_eq!(skill.taken, [claude.join("tidy"), codex.join("tidy")]);
        assert!(!skill.can_link());
        skills.unlink("tidy").unwrap();
        assert_eq!(
            fs::read_to_string(claude.join("tidy").join(FILE)).unwrap(),
            "mine"
        );
        assert_eq!(fs::read_link(codex.join("tidy")).unwrap(), dir.path());
    }

    #[test]
    fn a_skill_for_people_stays_away_from_agents_that_would_start_it() {
        let (dir, skills) = setup();
        add(&skills, "deploy", "");
        skills.link("deploy").unwrap();
        let shared = dir.path().join("home").join(SHARED).join("deploy");
        assert!(shared.is_symlink());

        let text = "---\nname: deploy\ndescription: x\ndisable-model-invocation: true\n---\n";
        fs::write(skills.file("deploy"), text).unwrap();
        let skill = only(&skills);
        assert!(skill.manual && skill.misplaced && skill.can_link());
        skills.link("deploy").unwrap();
        assert!(!shared.is_symlink());
        assert_eq!(only(&skills).linked, ["Claude Code", "Codex"]);
        assert!(!only(&skills).can_link());
    }

    #[test]
    fn links_to_a_deleted_skill_can_be_cleared_and_others_stay() {
        let (dir, skills) = setup();
        add(&skills, "old", "");
        add(&skills, "new", "");
        skills.link("old").unwrap();
        skills.link("new").unwrap();
        let claude = dir.path().join("home/.claude/skills");
        symlink(Path::new("/nowhere/else"), &claude.join("theirs")).unwrap();
        assert!(skills.leftovers().is_empty());
        fs::remove_dir_all(skills.folder().join("old")).unwrap();
        assert_eq!(skills.leftovers().len(), 3);
        skills.remove_leftovers().unwrap();
        assert!(skills.leftovers().is_empty());
        assert!(claude.join("theirs").is_symlink() && claude.join("new").exists());
    }

    #[test]
    fn a_new_skill_is_one_that_agents_take() {
        let (_dir, skills) = setup();
        let file = skills.create("weekly-review").unwrap();
        assert!(
            fs::read_to_string(file)
                .unwrap()
                .contains("# Weekly review")
        );
        assert_eq!(only(&skills).problem, None);
        assert!(skills.create("weekly-review").is_err());
        for name in [
            "",
            "Big",
            "a b",
            "a--b",
            "-a",
            "../a",
            "a/b",
            &"a".repeat(65),
        ] {
            assert!(skills.create(name).is_err(), "{name}");
        }
        assert!(skills.link("../a").is_err());
        only(&skills);
    }

    #[test]
    fn the_front_matter_is_read_as_agents_write_it() {
        let front = front_matter(
            "---\nname: a\ndescription: >-\n  Two\n  lines.\nquoted: \"x: y\"\nplain: one\n  two\n---\nname: b\n",
        );
        assert_eq!(value(front, "description").unwrap(), "Two lines.");
        assert_eq!(value(front, "quoted").unwrap(), "x: y");
        assert_eq!(value(front, "plain").unwrap(), "one two");
        assert_eq!(value(front, "other"), None);
        assert_eq!(front_matter("name: a\n"), "");
    }

    #[test]
    fn a_skill_that_agents_would_not_take_says_why() {
        let (_dir, skills) = setup();
        add(&skills, "tidy", "");
        fs::write(skills.file("tidy"), "---\nname: other\n---\n").unwrap();
        assert!(only(&skills).problem.unwrap().contains("“other”"));
        fs::write(skills.file("tidy"), "Text.").unwrap();
        assert!(only(&skills).problem.unwrap().contains("no name"));
    }
}
