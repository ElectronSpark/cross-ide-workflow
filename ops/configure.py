"""Check the three project MCP entries. Use --apply to create missing files."""

import argparse
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tomllib


# Keep the lexical path until every component has been checked for redirection.
SCRIPT = Path(__file__).absolute()
OPS = SCRIPT.parent
PROJECT = OPS.parent
TARGETS = {
    "codex": ".codex/config.toml",
    "claude": ".mcp.json",
    "antigravity": ".agents/mcp_config.json",
}
FLAGS = ["-I", "-B", "-X", "utf8"]


def inspect_path(path: Path, *, directory=False, optional=False):
    """Return lstat for a plain file/folder, refusing links along the whole path."""
    for item in (*reversed(path.parents), path):
        try:
            info = item.lstat()
        except FileNotFoundError:
            if optional:
                return None
            raise
        if (stat.S_ISLNK(info.st_mode)
                or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise ValueError("redirected path")
        if item != path or directory:
            if not stat.S_ISDIR(info.st_mode):
                raise ValueError("unexpected path component")
        elif not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise ValueError("unexpected file or hard link")
    return info


def adapter(client: str, action: str) -> bytes:
    entry = OPS / "adapters" / client / "entry.py"
    inspect_path(entry)
    result = subprocess.run(
        [sys.executable, *FLAGS, entry, action, "--python", sys.executable],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        cwd=PROJECT, timeout=20, check=True,
    )
    return result.stdout


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate JSON key")
    return obj


def render(client: str) -> bytes:
    # Never derive a write destination from subprocess output.
    records = json.loads(adapter(client, "render").decode("utf-8"),
                         object_pairs_hook=unique_object)
    if (not isinstance(records, list) or len(records) != 1
            or not isinstance(records[0], dict) or set(records[0]) != {"path", "content"}
            or records[0]["path"] != TARGETS[client]
            or not isinstance(records[0]["content"], str)):
        raise ValueError("unexpected render manifest")
    content = records[0]["content"]
    entry = OPS / "adapters" / client / "entry.py"
    server = {"command": sys.executable, "args": [*FLAGS, str(entry.resolve(strict=True))]}
    if client == "codex":
        actual = tomllib.loads(content)
        expected = {"mcp_servers": {"workflow_hub": {**server, "required": True}}}
        if actual != expected or actual["mcp_servers"]["workflow_hub"]["required"] is not True:
            raise ValueError("unexpected Codex settings")
    else:
        if client == "claude":
            server["type"] = "stdio"
        elif client == "antigravity":
            server["tools"] = {k: {"eager": True} for k in ("km_status", "km_list", "km_session")}
        if json.loads(content, object_pairs_hook=unique_object) != {"mcpServers": {"workflow_hub": server}}:
            raise ValueError("unexpected MCP settings")
    return content.encode("utf-8")


def present(path: Path, expected: bytes) -> bool:
    info = inspect_path(path, optional=True)
    if info is None:
        return False
    if info.st_size != len(expected):
        raise ValueError("configuration differs")
    with path.open("rb") as file:
        opened = os.fstat(file.fileno())
        if not os.path.samestat(info, opened) or opened.st_nlink != 1:
            raise ValueError("configuration changed")
        if file.read(len(expected) + 1) != expected:
            raise ValueError("configuration differs")
    return True


ERRORS = (OSError, ValueError, RuntimeError, subprocess.SubprocessError)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--apply", action="store_true", help="create missing files only")
    args = parser.parse_args()
    label = "ops/configure.py"
    try:
        inspect_path(SCRIPT)
        # Complete all rendering and conflict checks before creating even a directory.
        plans = {}
        for client, label in TARGETS.items():
            path = PROJECT / label
            content = render(client)
            exists = present(path, content)
            plans[client] = (path, content, exists)
            print(f"{label}: {'unchanged' if exists else 'missing'}")
    except ERRORS:
        print(f"{label}: preflight failed (conflict, unsafe path or invalid adapter). "
              "No files created.", file=sys.stderr)
        return 1

    if args.apply:
        try:
            for client, (path, content, exists) in plans.items():
                label = TARGETS[client]
                if exists:
                    continue
                if inspect_path(path.parent, directory=True, optional=True) is None:
                    path.parent.mkdir()
                inspect_path(path.parent, directory=True)
                if present(path, content):
                    continue
                # Exclusive creation also protects files appearing after preflight.
                with path.open("xb") as file:
                    file.write(content)
                    file.flush()
                    os.fsync(file.fileno())
                print(f"{label}: created")
        except ERRORS:
            print(f"{label}: creation failed. Earlier creations retained. "
                  "Inspect the project before retrying.", file=sys.stderr)
            return 1

    success = True
    for client, (path, content, _) in plans.items():
        try:
            exists = present(path, content)
            adapter(client, "check")
            if not exists:
                raise ValueError("missing configuration")
        except ERRORS:
            print(f"{TARGETS[client]}: check failed", file=sys.stderr)
            success = False
        else:
            print(f"{TARGETS[client]}: check OK")
    if not success and not args.apply:
        print("Use --apply to create missing files.", file=sys.stderr)
    return 0 if success else 1


if __name__ == "__main__":
    raise SystemExit(main())
