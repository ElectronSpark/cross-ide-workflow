"""Claude Code project configuration and stdio bridge for this workspace."""

import argparse
import json
from pathlib import Path
import sys


ENTRY = Path(__file__).resolve()
OPS = ENTRY.parents[2]
PROJECT = OPS.parent
CONFIG = PROJECT / ".mcp.json"


def configuration(python: Path) -> dict:
    if not python.is_absolute():
        raise ValueError("--python must be an absolute path")
    # Claude Code expands environment references even inside command and args.
    if any("${" in str(path) for path in (python, ENTRY)):
        raise ValueError("environment references in launch paths are not supported")
    return {
        "mcpServers": {
            "workflow_hub": {
                "type": "stdio",
                "command": str(python),
                "args": ["-I", "-B", "-X", "utf8", str(ENTRY)],
            }
        }
    }


def unique_object(pairs: list[tuple]) -> dict:
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate JSON key")
    return obj


def check(python: Path, expected: dict) -> int:
    if not python.is_file():
        print("claude: Python executable not found", file=sys.stderr)
        return 1
    if CONFIG.resolve() != CONFIG or not CONFIG.is_file():
        print("claude: expected a regular project .mcp.json", file=sys.stderr)
        return 1
    try:
        actual = json.loads(CONFIG.read_text(encoding="utf-8"),
                            object_pairs_hook=unique_object)
    except (ValueError, RecursionError):
        print("claude: invalid UTF-8 JSON or duplicate keys in .mcp.json", file=sys.stderr)
        return 1
    if actual != expected:
        print("claude: .mcp.json differs from the expected workflow_hub configuration",
              file=sys.stderr)
        return 1
    print("claude: project .mcp.json OK")
    return 0


def main() -> int:
    if len(sys.argv) == 1:
        sys.path.insert(0, str(OPS))
        from kmhub.entry import serve

        return serve("claude")

    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("action", choices=("render", "check"))
    parser.add_argument("--python", required=True, type=Path)
    args = parser.parse_args()
    try:
        expected = configuration(args.python)
        if args.action == "render":
            content = json.dumps(expected, ensure_ascii=False, indent=2) + "\n"
            print(json.dumps([{"path": CONFIG.name, "content": content}]))
            return 0
        return check(args.python, expected)
    except ValueError as exc:
        parser.error(str(exc))
    except (OSError, RuntimeError):
        print("claude: cannot inspect the project configuration or interpreter",
              file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
