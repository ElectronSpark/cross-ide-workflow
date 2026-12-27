"""Check an existing synthetic report and negative controls, never a live workspace."""
from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile


def review(exe, source, accept):
    outcome=subprocess.run([exe,'drill',source],capture_output=True,timeout=15)
    report=json.loads(outcome.stdout)
    assert (outcome.returncode==0)==accept and report['transfer'] is False
    assert report['covered'] is accept
    return report


def check(exe, source):
    original=source.read_bytes()
    known=json.loads(original)
    report=review(exe,source,True)
    assert report['report_sha256']==sha256(original).hexdigest()
    assert report['threshold']=='PEND-OPS' and report['rpo_ms'] is None
    assert len(report['cases'])==8
    assert [c['outcome'] for c in report['cases']]==['resumed']*7+['blocked']
    for i,row in enumerate(report['cases']):
        case=known['cases'][i]
        assert case['case']==row['case']
        for j,k in enumerate(['readable_ms','single_writer_ms','progress_ms']):
            assert row['elapsed_ms'][j]==(None if case[k] is None else case[k]-case['start_ms'])
    with tempfile.TemporaryDirectory(prefix='km-s79-evidence-') as tmp:
        path=Path(tmp)/'synthetic.json'
        for change in [
            lambda x:x.pop(), lambda x:x.append(x[0]),
            lambda x:x[0].update(case=x[1]['case']),
            lambda x:x[1].update(verified_ms=x[1]['observed_ms']+1),
            lambda x:x[2].update(progress_ms=1),
            lambda x:x[3].update(single_writer_ms=None),
            lambda x:x[4].update(recovered=x[4]['before']+1),
            lambda x:x[5].update(loss_commits=1),
            lambda x:x[6].update(refusals=[]),
            lambda x:x[7].update(loss_commits=0),
            lambda x:x[7].update(outcome='resumed'),
            lambda x:x[7]['evidence'].update(transfer=True)]:
            rows=deepcopy(known)
            change(rows['cases'])
            path.write_text(json.dumps(rows),encoding='ascii')
            review(exe,path,False)
    assert source.read_bytes()==original
    print('PASS 8 cases, 12 falsified reports rejected, no transfer')


if __name__=='__main__':
    if not __debug__:
        raise SystemExit('assertions required')
    check(*(Path(a).resolve(strict=True) for a in sys.argv[1:]))
