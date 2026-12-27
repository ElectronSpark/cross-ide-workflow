"""Read-only MCP diagnostics. Run with the deployed Python: -I -B -X utf8 ops/probe.py.

Exit codes: 0 verified, 2 invalid configuration, 3 launch/protocol failure,
4 inconsistent tools or identities, 5 timeout. No real IDE or model is started.
"""

import json
from pathlib import Path
import subprocess
import sys
import threading
import tomllib


OPS = Path(__file__).resolve().parent
ROOT = OPS.parent
CONFIGS = {
    "codex": ".codex/config.toml",
    "claude": ".mcp.json",
    "antigravity": ".agents/mcp_config.json",
}
PROTOCOL = "2025-11-25"
MODERN = "2026-07-28"
TIMEOUT = 12  # seconds per child, including shutdown
MAX_LINE = 1 << 20
TOOLS = {
    "km_status", "km_list", "km_get", "km_events", "km_create", "km_claim",
    "km_handoff", "km_accept", "km_pause", "km_ack_stop", "km_block",
    "km_submit", "km_review", "km_resource", "km_review_packet", "km_session",
}
if (OPS / "lane_view.py").is_file():
    TOOLS.add("km_lane_view")


def expect(valid):
    if not valid:
        raise ValueError("invalid configuration or response")


def unique_object(pairs):
    data = dict(pairs)
    expect(len(data) == len(pairs))
    return data


def local_file(path):
    current = ROOT
    for part in path.relative_to(ROOT).parts:
        current /= part
        expect(not current.is_symlink() and not current.is_junction())
    expect(path.is_file())


def verified_command(client):
    path = ROOT / CONFIGS[client]
    entry = OPS / "adapters" / client / "entry.py"
    local_file(path)
    local_file(entry)
    expect(path.stat().st_size <= 65536)
    raw = path.read_text(encoding="utf-8")
    args = ["-I", "-B", "-X", "utf8", str(entry)]
    server = {"command": sys.executable, "args": args}
    if client == "codex":
        data = tomllib.loads(raw)
        server["required"] = True
        expect(data == {"mcp_servers": {"workflow_hub": server}})
        expect(data["mcp_servers"]["workflow_hub"]["required"] is True)
    else:
        data = json.loads(raw, object_pairs_hook=unique_object)
        if client == "claude":
            server["type"] = "stdio"
            expect("${" not in sys.executable and "${" not in str(entry))
        elif client == "antigravity":
            server["tools"] = {k: {"eager": True} for k in ("km_status", "km_list", "km_session")}
        expect(data == {"mcpServers": {"workflow_hub": server}})
    # Launch only these fixed values, never a command reread after the check.
    return [sys.executable, *args]


def rpc(process, method, params, request_id=None):
    message = {"jsonrpc": "2.0", "method": method, "params": params}
    if request_id is not None:
        message["id"] = request_id
    process.stdin.write((json.dumps(message) + "\n").encode("utf-8"))
    process.stdin.flush()
    if request_id is None:
        return
    line = process.stdout.readline(MAX_LINE + 1)
    expect(len(line) <= MAX_LINE and line.endswith(b"\n"))
    reply = json.loads(line.decode("utf-8"), object_pairs_hook=unique_object)
    expect(isinstance(reply, dict) and reply.get("jsonrpc") == "2.0")
    expect(type(reply.get("id")) is int and reply["id"] == request_id)
    expect("error" not in reply and isinstance(reply.get("result"), dict))
    return reply["result"]


def check_modern(response, cacheable):
    expect(response.get("resultType") == "complete")
    info = response.get("_meta", {}).get("io.modelcontextprotocol/serverInfo", {})
    expect(info.get("name") == "workflow_hub" and info.get("version"))
    if cacheable:
        expect(type(response.get("ttlMs")) is int and response["ttlMs"] >= 0)
        expect(response.get("cacheScope") == "private")
    else:
        expect("ttlMs" not in response and "cacheScope" not in response)


def exchange(process, client, protocol=PROTOCOL):
    info = {"name": "km-local-probe", "version": "1.0"}
    params = {}
    if protocol == MODERN:
        params = {"_meta": {"io.modelcontextprotocol/protocolVersion": MODERN,
                            "io.modelcontextprotocol/clientCapabilities": {},
                            "io.modelcontextprotocol/clientInfo": info}}
        hello = rpc(process, "server/discover", params, 1)
        check_modern(hello, True)
        expect(MODERN in hello.get("supportedVersions", []))
    else:
        hello = rpc(process, "initialize", {"protocolVersion": PROTOCOL,
                    "capabilities": {}, "clientInfo": info}, 1)
        expect(hello.get("protocolVersion") == PROTOCOL)
        rpc(process, "notifications/initialized", {})
    expect(isinstance(hello.get("capabilities"), dict) and "tools" in hello["capabilities"])
    listing = rpc(process, "tools/list", params, 2)
    if protocol == MODERN:
        check_modern(listing, True)
    tools = listing.get("tools")
    expect(isinstance(tools, list) and len(tools) == len(TOOLS) and not listing.get("nextCursor"))
    catalog = {item["name"]: item for item in tools}
    expect(catalog.keys() == TOOLS)
    result = rpc(process, "tools/call", {**params, "name": "km_status", "arguments": {}}, 3)
    if protocol == MODERN:
        check_modern(result, False)
    expect(result.get("isError", False) is False)
    content = result["content"]
    expect(isinstance(content, list) and content and content[0]["type"] == "text")
    status = json.loads(content[0]["text"], object_pairs_hook=unique_object)
    expect(isinstance(status, dict) and status.get("ok") is True and status.get("client") == client)
    for key in ("project_id", "run_id"):
        expect(isinstance(status.get(key), str) and status[key].strip())
    return catalog, status["project_id"], status["run_id"]


def probe(client, command, protocol=PROTOCOL):
    # A watchdog also bounds blocking pipe reads on Windows. Close stdin to
    # request a normal MCP shutdown, and reap the local process on every path.
    with subprocess.Popen(command, cwd=ROOT, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as process:
        expired = threading.Event()

        def terminate():
            expired.set()
            process.kill()

        timer = threading.Timer(TIMEOUT, terminate)
        timer.start()
        try:
            result = exchange(process, client, protocol)
            process.stdin.close()
            expect(process.wait() == 0)
            return result
        finally:
            timer.cancel()
            timer.join()
            if process.poll() is None:
                process.kill()
            if expired.is_set():
                raise TimeoutError from None


def main():
    commands = {}
    for client in CONFIGS:
        try:
            commands[client] = verified_command(client)
        except (OSError, ValueError, RecursionError):
            print(f"{client}: configuration or local entry rejected", file=sys.stderr)
            return 2

    results = []
    for client, protocol in ((c, p) for c in commands for p in (MODERN, PROTOCOL)):
        try:
            results.append(probe(client, commands[client], protocol))
        except TimeoutError:
            print(f"{client} {protocol}: MCP probe timed out", file=sys.stderr)
            return 5
        except (OSError, ValueError, TypeError, KeyError, IndexError, RecursionError, AttributeError):
            print(f"{client} {protocol}: MCP launch, handshake, tool list or status failed", file=sys.stderr)
            return 3
    catalogs, projects, runs = zip(*results)
    if (any(catalog != catalogs[0] for catalog in catalogs[1:])
            or len(set(projects)) != 1 or len(set(runs)) != len(results)):
        print("MCP tool definitions or connection identities disagree", file=sys.stderr)
        return 4
    print(f"OK: codex, claude, antigravity | MCP {MODERN} and {PROTOCOL} | "
          f"{len(TOOLS)} matching tools | 1 project | {len(results)} distinct runs | km_status only")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
