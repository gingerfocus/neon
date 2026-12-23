//! Copy snapshots to a machine, then link only paths managed by this source.
use crate::skill_links::Skills;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
};

const INSTALLER: &str = include_str!("deploy.py");

/// SSH aliases and user@host destinations; options and shell syntax are not hosts.
pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-@:[]".contains(&b))
}

fn files(folder: &Path, relative: &Path, out: &mut Vec<Value>) -> io::Result<()> {
    for entry in fs::read_dir(folder.join(relative))? {
        let entry = entry?;
        let path = relative.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            out.push(json!({"path": path.to_str().ok_or(io::ErrorKind::InvalidFilename)?, "directory": true}));
            files(folder, &path, out)?;
        } else if kind.is_file() {
            out.push(json!({"path": path.to_str().ok_or(io::ErrorKind::InvalidFilename)?, "bytes": fs::read(entry.path())?, "executable": executable(&entry.metadata()?)}));
        } else {
            return Err(io::Error::other(format!(
                "Cannot deploy symbolic links or special files: {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}
#[cfg(not(unix))]
fn executable(_: &fs::Metadata) -> bool {
    false
}

pub fn skills_payload(skills: &Skills) -> io::Result<Value> {
    let mut items = Vec::new();
    for skill in skills.list()? {
        if let Some(problem) = skill.problem {
            return Err(io::Error::other(format!("{}: {problem}", skill.name)));
        }
        // Also exclude traversal and names which agents cannot load.
        if !crate::skill_links::is_name(&skill.name) {
            return Err(io::Error::other(format!(
                "Invalid skill name: {}",
                skill.name
            )));
        }
        let folder = skills.folder().join(&skill.name);
        if fs::symlink_metadata(&folder)?.is_symlink() {
            return Err(io::Error::other(format!(
                "Skill {} is a symbolic link",
                skill.name
            )));
        }
        let mut contents = Vec::new();
        files(&folder, Path::new(""), &mut contents)?;
        items.push(json!({"name": skill.name, "manual": skill.manual, "files": contents}));
    }
    Ok(json!({"source": source_id(skills.folder()), "skills": items}))
}

pub fn instructions_payload(file: &Path) -> io::Result<Value> {
    let file = file.canonicalize()?;
    Ok(json!({"source": source_id(&file), "instructions": fs::read(&file)?}))
}

fn source_id(path: &Path) -> String {
    format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()))
}

/// Uses the user's SSH configuration and known hosts. No interactive prompts.
/// `None` installs to this computer, using the same ownership rules.
pub fn install(host: Option<&str>, payload: Value) -> io::Result<String> {
    let mut command = if let Some(host) = host {
        if !valid_host(host) {
            return Err(io::Error::other("Enter an SSH alias or user@host."));
        }
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=2",
            "--",
            host,
        ]);
        cmd.arg(format!("python3 -c '{}'", INSTALLER.replace('\'', "'\\''")));
        cmd
    } else {
        let mut cmd = Command::new("python3");
        cmd.args(["-c", INSTALLER]);
        cmd
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let input = serde_json::to_vec(&payload)?;
    let sent = child.stdin.take().expect("piped stdin").write_all(&input);
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    sent?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn source() -> (tempfile::TempDir, Skills) {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("Skills");
        fs::create_dir_all(folder.join("tidy/scripts")).unwrap();
        fs::write(
            folder.join("tidy/SKILL.md"),
            "---\nname: tidy\ndescription: Tidy files\n---\n",
        )
        .unwrap();
        fs::create_dir(folder.join("tidy/empty")).unwrap();
        fs::write(folder.join("tidy/scripts/run"), b"#!/bin/sh\necho ok\n").unwrap();
        fs::set_permissions(
            folder.join("tidy/scripts/run"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let skills = Skills::open(&folder, &temp.path().join("source-home")).unwrap();
        (temp, skills)
    }

    fn run(home: &Path, payload: &Value) -> std::process::Output {
        let mut child = Command::new("python3")
            .args(["-c", &INSTALLER.replace("Path.home()", "Path(sys.argv[1])")])
            .arg(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&serde_json::to_vec(payload).unwrap())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    #[test]
    fn copies_assets_updates_snapshots_and_respects_manual_skills() {
        let (_source, skills) = source();
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join(".claude")).unwrap();
        let payload = skills_payload(&skills).unwrap();
        assert!(run(home.path(), &payload).status.success());
        let linked = home.path().join(".claude/skills/tidy");
        assert!(linked.is_symlink());
        assert!(linked.join("empty").is_dir());
        assert_eq!(
            fs::read(linked.join("scripts/run")).unwrap(),
            b"#!/bin/sh\necho ok\n"
        );
        assert_ne!(
            fs::metadata(linked.join("scripts/run"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
        fs::remove_file(skills.folder().join("tidy/scripts/run")).unwrap();
        fs::write(
            skills.file("tidy"),
            "---\nname: tidy\ndescription: Changed\ndisable-model-invocation: true\n---\n",
        )
        .unwrap();
        assert!(
            run(home.path(), &skills_payload(&skills).unwrap())
                .status
                .success()
        );
        assert!(!linked.join("scripts/run").exists());
        assert!(
            fs::read_to_string(linked.join("SKILL.md"))
                .unwrap()
                .contains("Changed")
        );
        assert!(!home.path().join(".agents/skills/tidy").is_symlink());
        assert!(!home.path().join(".codex").exists());
    }

    #[test]
    fn conflicts_abort_before_updating_existing_deployments() {
        let (_source, skills) = source();
        let home = tempfile::tempdir().unwrap();
        assert!(
            run(home.path(), &skills_payload(&skills).unwrap())
                .status
                .success()
        );
        fs::create_dir_all(home.path().join(".codex/skills/tidy")).unwrap();
        fs::write(home.path().join(".codex/skills/tidy/SKILL.md"), "mine").unwrap();
        fs::write(
            skills.file("tidy"),
            "---\nname: tidy\ndescription: Changed\n---\n",
        )
        .unwrap();
        let output = run(home.path(), &skills_payload(&skills).unwrap());
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("Existing files"));
        assert_eq!(
            fs::read_to_string(home.path().join(".codex/skills/tidy/SKILL.md")).unwrap(),
            "mine"
        );
        assert!(
            fs::read_to_string(home.path().join(".agents/skills/tidy/SKILL.md"))
                .unwrap()
                .contains("Tidy files")
        );
    }

    #[test]
    fn instructions_update_only_the_links_owned_by_this_source() {
        let source = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join(".codex")).unwrap();
        let file = source.path().join("AGENT.md");
        fs::write(&file, "Use tests.").unwrap();
        assert!(
            run(home.path(), &instructions_payload(&file).unwrap())
                .status
                .success()
        );
        let target = home.path().join(".codex/AGENTS.md");
        assert_eq!(fs::read_to_string(&target).unwrap(), "Use tests.");
        fs::write(&file, "Run checks.").unwrap();
        assert!(
            run(home.path(), &instructions_payload(&file).unwrap())
                .status
                .success()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "Run checks.");
        fs::remove_file(&target).unwrap();
        fs::write(&target, "My instructions").unwrap();
        assert!(
            !run(home.path(), &instructions_payload(&file).unwrap())
                .status
                .success()
        );
        assert_eq!(fs::read_to_string(target).unwrap(), "My instructions");
    }

    #[test]
    fn rejects_symlinked_assets_and_invalid_hosts() {
        let (_source, skills) = source();
        symlink("/etc/passwd", skills.folder().join("tidy/leak")).unwrap();
        assert!(skills_payload(&skills).is_err());
        for host in [
            "",
            "-oProxyCommand=bad",
            "host;touch /tmp/bad",
            "user@host echo",
            "$(bad)",
            "host\n",
        ] {
            assert!(!valid_host(host), "{host}");
        }
        for host in ["brickbook", "user@host", "192.168.1.2", "::1", "user@[::1]"] {
            assert!(valid_host(host));
        }
    }
}
