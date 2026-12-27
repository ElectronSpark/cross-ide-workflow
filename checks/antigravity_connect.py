"""Verify the installed local project paths. No read of task content or credentials."""
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'checks'))
from antigravity_web import ACTOR, TOOLS, stdio


def check():
    if not __debug__ or sys.platform != 'win32' or not Path.cwd().samefile(ROOT):
        raise SystemExit('Use Windows in the original project root with assertions enabled')
    local = Path(os.environ['USERPROFILE'])/'AppData'/'Local'/'Workflow35'
    bridge = local/'releases'/'4.0.1-ag'/'workflow-antigravity.exe'
    config = json.loads((ROOT/'.agents'/'mcp_config.json').read_bytes())
    entry = config['mcpServers']['workflow_ag']
    assert entry == dict(command=str(bridge), args=['--runtime', str(local/'live'), 'stdio'],
                         cwd=str(ROOT), tools={'workflow_connect': {'eager': True}}), 'unexpected server entry'
    skill = Path('skills/workflow-connect/SKILL.md')
    assert (ROOT/'.agents'/skill).read_bytes() == (ROOT/'ops/antigravity'/skill).read_bytes()

    def safe(packet):
        assert all(key not in packet for key in (b'"seat"', b'"access"', b'"material"', b'"candidate"'))

    def cli(op):
        data = b'{"name":"workflow_summary","arguments":{}}' if op == 'call' else b''
        child = subprocess.run([str(ROOT/'workflow-ag.cmd'), op], input=data, capture_output=True,
                               cwd=ROOT, timeout=12)
        assert child.returncode == 0 and not child.stderr, 'local bridge failed'
        safe(child.stdout)
        return json.loads(child.stdout)

    def verified(d, via):
        assert set(d) == {'transport', 'actor', 'protocol', 'paused', 'version', 'pending',
                          'interfaces', 'tools', 'epoch'}
        assert d.pop('transport') == via
        assert d['actor'] == ACTOR and d['protocol'] == 1 and sorted(d['tools']) == sorted(TOOLS)
        assert d['interfaces'] == ['inbox', 'decisions', 'knowledge', 'receipt', 'action']
        return d

    current = verified(cli('connect'), 'local')
    assert current == verified(cli('call'), 'local')
    with stdio([entry['command'], *entry['args'][:-1]], Path(entry['cwd']), safe) as call:
        assert current == verified(call('connect'), 'stdio')
        assert current == verified(call('summary'), 'stdio')
    print('Both local paths verified. Tools:', len(TOOLS), 'actor:', ACTOR,
          'version:', current['version'], 'paused:', current['paused'], 'pending:', current['pending'])


if __name__ == '__main__':
    check()
