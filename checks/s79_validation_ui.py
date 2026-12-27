"""Browser authorizations are distinct from dispatches and validation receipts."""
from pathlib import Path
import json
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))

from s79_browser import browser
from s79_validation import validation_trial, catalog, advance, wait_result
from s7_native import calls, MARKER


if __name__ == '__main__':
    exe, fixture, manifest = (Path(s).resolve(strict=True) for s in sys.argv[1:])
    if not __debug__ or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Use the synthetic S7 fixture and enable assertions')
    tools = json.loads(manifest.read_text('utf-8-sig'))
    for width in (1280, 360):
        with validation_trial(exe, fixture, tools) as p:
            p.action('new', title='S7-A2', detail='S7-A2')
            browser(p, 'validate', width)
            c = catalog(p)
            assert c['approvals'][0]['revoked'] and not c['runs'] and not calls(p)
            advance(p)
            before = p.status()
            gate, = before['team']['validation_gates']
            assert gate['job'] == 1 and not gate['ready']
            result = wait_result(p, 2, timeout=660)
            assert result['status'] == 'passed', (result.get('error'), [r['kind'] for r in result['steps'] if not r['passed']])
            browser(p, 'validated', width)
            assert len(catalog(p)['runs']) == 1 and len(calls(p)) == 3
            assert p.status()['items'][0]['state'] == 'acceptance'
    print('PASS two approvals, revoked first, one automatic suite, no re-dispatch or acceptance')
