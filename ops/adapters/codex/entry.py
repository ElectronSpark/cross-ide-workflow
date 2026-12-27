"""Local Codex MCP entry point. Only the installer writes project configuration."""

import argparse
import json
from pathlib import Path
import sys
import tomllib


ENTRY = Path(__file__).resolve()
OPS = ENTRY.parents[2]
PROJECT = OPS.parent
CONFIG = ".codex/config.toml"


def render(python: Path) -> str:
    # JSON basic strings and arrays of strings also parse as TOML. Keep Unicode
    # intact, since JSON surrogate pairs for non-BMP characters aren't valid TOML.
    command = json.dumps(str(python), ensure_ascii=False)
    args = json.dumps(["-I", "-B", "-X", "utf8", str(ENTRY)], ensure_ascii=False)
    return (
        "[mcp_servers.workflow_hub]\n"
        f"command = {command}\n"
        f"args = {args}\n"
        "required = true\n"
    )


def check(python: Path, expected: str) -> int:
    if not python.is_file():
        sys.stderr.write("codex: Python executable is missing.\n")
        return 1
    path = PROJECT / CONFIG
    for part in (path.parent, path):
        if part.is_symlink() or part.is_junction():
            sys.stderr.write("codex: refusing redirected project configuration.\n")
            return 1
    try:
        with path.open("rb") as file:
            actual = tomllib.load(file)
    except (OSError, ValueError):
        # Do not print the contents or parse errors of unexpected configuration.
        sys.stderr.write(f"codex: missing, unreadable or invalid {CONFIG}.\n")
        return 1
    if (actual != tomllib.loads(expected)
            or actual["mcp_servers"]["workflow_hub"]["required"] is not True):
        sys.stderr.write(f"codex: unexpected settings in {CONFIG}.\n")
        return 1
    return 0


def main() -> int:
    if len(sys.argv) == 1:
        sys.path.insert(0, str(OPS))
        from kmhub.entry import serve

        return serve("codex")

    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("mode", choices=("render", "check"))
    parser.add_argument("--python", type=Path, required=True)
    args = parser.parse_args()
    if not args.python.is_absolute():
        parser.error("--python requires an absolute path")
    content = render(args.python)
    if args.mode == "render":
        print(json.dumps([{"path": CONFIG, "content": content}], ensure_ascii=False))
        return 0
    return check(args.python, content)


if __name__ == "__main__":
    raise SystemExit(main())
