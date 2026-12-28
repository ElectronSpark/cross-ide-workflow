"""Pair only a temporary s4_web.Pilot, never reuse keys in Chrome or pass them to node."""
import json
import re
import subprocess
from pathlib import Path


def browser(p, scenario, width=1280, *, packet=None):
    assert (p.path.parent.name.startswith(('workflow-s4-','workflow-s7-pilot-')) and p.path.name=='pilot'
            and p.status()['mode']=='pilot' and p.port!=17836)
    script = Path(__file__).with_suffix('.cjs')
    with subprocess.Popen(['node',script,str(p.port),scenario,str(width)],
                          stdin=subprocess.PIPE if packet else None,stdout=subprocess.PIPE,text=True,encoding='utf8') as child:
        try:
            pair = child.stdout.readline().strip()
            if not re.fullmatch(r'[a-f0-9]{20}',pair):
                raise RuntimeError('Pilot browser pairing failed')
            p.call('approve-browser',dict(code=pair))
            if scenario == 'race':
                if child.stdout.readline().strip() != 'HOLD':
                    raise RuntimeError('Pilot browser did not signal HOLD')
                p.action('new', title='Synthetic UI version', detail='No provider')
            output,_ = child.communicate(json.dumps(packet) if packet else None,timeout=110)
            if child.returncode:
                raise RuntimeError('Pilot browser exited unsuccessfully')
            result=json.loads(output)
            assert result['passed']==scenario
            print('PASS',scenario,width,result.get('count'))
        finally:
            if child.poll() is None:
                child.kill()
