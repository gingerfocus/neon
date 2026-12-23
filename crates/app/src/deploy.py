# Runs with Python 3 on the destination. Input is data, never shell code.
import json
import os
from pathlib import Path
import sys
import tempfile


def install(data, home):
    source = data["source"]
    if len(source) != 64 or any(c not in "0123456789abcdef" for c in source):
        raise ValueError("Invalid deployment source")
    root = home / ".local/share/neon/deployed" / source
    agents = [
        (".claude", ".claude/skills", ".claude/CLAUDE.md", True),
        (".codex", ".codex/skills", ".codex/AGENTS.md", True),
        (".config/opencode", ".config/opencode/skills", ".config/opencode/AGENTS.md", False),
        (".gemini", ".gemini/config/skills", ".gemini/GEMINI.md", False),
        (None, ".agents/skills", ".agents/AGENTS.md", False),
    ]
    writes, links, removals = [], [], []
    for skill in data.get("skills", []):
        name = skill["name"]
        if not name or len(name) > 64 or any(not p or any(c not in "abcdefghijklmnopqrstuvwxyz0123456789" for c in p) for p in name.split("-")):
            raise ValueError("Invalid skill name")
        target = root / "skills" / name
        writes.append((target, skill["files"]))
        for marker, folder, _, manual in agents:
            at = home / folder / name
            owned = at.is_symlink() and os.readlink(at) == str(target)
            if skill["manual"] and not manual:
                if owned:
                    removals.append(at)
            elif marker is None or (home / marker).is_dir():
                links.append((at, target))
    if "instructions" in data:
        target = root / "AGENT.md"
        writes.append((target, data["instructions"]))
        for marker, _, filename, _ in agents:
            if marker is None or (home / marker).is_dir():
                links.append((home / filename, target))
    # Check every destination before changing anything. Unrelated files stay intact.
    conflicts = [str(at) for at, target in links if os.path.lexists(at) and not (at.is_symlink() and os.readlink(at) == str(target))]
    if conflicts:
        raise ValueError("Existing files were left intact: " + ", ".join(conflicts))
    root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".stage-", dir=root) as staging:
        stage = Path(staging)
        prepared = []
        for index, (target, content) in enumerate(writes):
            new = stage / str(index)
            if isinstance(content, list) and (not content or isinstance(content[0], dict)) and target.name != "AGENT.md":
                new.mkdir()
                for entry in content:
                    relative = Path(entry["path"])
                    if relative.is_absolute() or ".." in relative.parts or not relative.parts:
                        raise ValueError("Invalid skill file path")
                    file = new / relative
                    if entry.get("directory"):
                        file.mkdir(parents=True, exist_ok=True)
                        continue
                    file.parent.mkdir(parents=True, exist_ok=True)
                    file.write_bytes(bytes(entry["bytes"]))
                    file.chmod(0o755 if entry["executable"] else 0o644)
            else:
                new.write_bytes(bytes(content))
            prepared.append((target, new))
        for target, new in prepared:
            target.parent.mkdir(parents=True, exist_ok=True)
            old = stage / (new.name + "-old")
            if os.path.lexists(target):
                target.rename(old)
            try:
                new.rename(target)
            except OSError:
                if old.exists():
                    old.rename(target)
                raise
        for at in removals:
            at.unlink()
        for at, target in links:
            if not os.path.lexists(at):
                at.parent.mkdir(parents=True, exist_ok=True)
                at.symlink_to(target)
    return "Deployed to " + str(home) + ": " + str(len(writes)) + " items, " + str(len(links)) + " agent links."


if __name__ == "__main__":
    try:
        print(install(json.load(sys.stdin), Path.home()))
    except Exception as error:
        print(str(error), file=sys.stderr)
        sys.exit(1)
