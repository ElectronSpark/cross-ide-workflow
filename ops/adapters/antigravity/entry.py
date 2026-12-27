"""Antigravity local MCP launcher and workspace configuration inspector."""

import argparse
import json
from pathlib import Path
import sys


ENTRY = Path(__file__).resolve()
OPS = ENTRY.parents[2]
PROJECT = OPS.parent
CONFIG = ".agents/mcp_config.json"


def configuration(python: Path) -> dict:
    return {
        "mcpServers": {
            "workflow_hub": {
                "command": str(python),
                "args": ["-I", "-B", "-X", "utf8", str(ENTRY)],
                "tools": {name: {"eager": True}
                          for name in ("km_status", "km_list", "km_session")},
            }
        }
    }


def unique_object(pairs: list[tuple]) -> dict:
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate JSON key")
    return result


def check(python: Path, expected: dict) -> int:
    # Do not execute the target interpreter, import kmhub or print untrusted input.
    if not python.is_file():
        print("antigravity: interpreter file missing", file=sys.stderr)
        return 1
    path = PROJECT / CONFIG
    try:
        current = PROJECT
        for part in path.relative_to(PROJECT).parts:
            current /= part
            if current.is_symlink() or current.is_junction():
                raise ValueError("linked configuration")
        if not path.is_file() or path.stat().st_size > 65536:
            raise ValueError("missing or oversized configuration")
        found = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_object)
    except (OSError, ValueError, RecursionError):
        print(f"antigravity: missing, linked or invalid {CONFIG}", file=sys.stderr)
        return 1
    if found != expected:
        print(f"antigravity: unexpected settings in {CONFIG}", file=sys.stderr)
        return 1
    print(f"antigravity: {CONFIG} OK")
    return 0


def main() -> int:
    if len(sys.argv) == 1:
        sys.path.insert(0, str(OPS))
        from kmhub.entry import serve

        return serve("antigravity")

    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("action", choices=("render", "check"))
    parser.add_argument("--python", type=Path, required=True)
    options = parser.parse_args()
    if not options.python.is_absolute():
        parser.error("--python must be an absolute interpreter path")
    expected = configuration(options.python)
    if options.action == "check":
        return check(options.python, expected)
    content = json.dumps(expected, ensure_ascii=False, indent=2) + "\n"
    print(json.dumps([{"path": CONFIG, "content": content}], ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
