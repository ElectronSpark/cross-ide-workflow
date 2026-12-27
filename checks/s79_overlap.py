"""Exercise a *real* fixed validation concurrently with a synthetic Codex provider."""
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import s79_validation as val
from s7_native import calls, native, wait_for, scoped_budget
from s79_browser import browser


def exercise(p, overlap):
    p.action('new', title='First group', detail='- S7-A1\n- S7-A2')
    p.action('new', title='Independent', detail='S7-B1')
    (p.work / 'release-first').touch()
    ticket = val.authorize(p, 1)
    scoped_budget(p, 9, groups=[1], overlap=True, want=409)
    scoped_budget(p, 9, groups=[3, 1], overlap=True, want=409)
    assert not calls(p)
    if overlap:
        browser(p, 'overlap')
    else:
        scoped_budget(p, 9, groups=[1, 3])
    assert native(p.status())['overlap'] == overlap
    # Wait for the validation record without pumping the scheduler.
    end = time.monotonic()+75
    saw = False
    while time.monotonic() < end:
        state = p.status()
        assert not state['issue'], state['issue']
        first, child, second = state['items']
        assert not child['attempt'] and not child['run']
        gate = state['team']['validation_gates'][0]
        if gate['pending']:
            if second['attempt']:
                assert overlap and first['state'] == 'acceptance'
                saw = True
                break
            if not overlap:
                break
        time.sleep(.1)
    else:
        raise AssertionError((state['scheduler'],gate, len(calls(p))))
    run = val.wait_result(p, ticket)
    val._check(run, True)
    state = wait_for(p, lambda s: not native(s)['pending'] and
                     s['items'][0]['state']=='acceptance', 'fixed pass')
    if overlap:
        assert saw and state['items'][2]['attempt']==1
    else:
        assert not state['items'][2]['attempt'] and len(calls(p))==3
    assert not state['items'][1]['attempt']
    val._accept(p, state['items'][0])
    for i in (1, 2):
        state = wait_for(p, lambda s: s['items'][i]['state']=='acceptance', 'continuation')
        val._accept(p, state['items'][i])
    state = p.status()
    ops = state['team']['command_center']['audit']
    assert ops['ok'] and all(j['state']=='done' for j in state['items'])
    assert len(calls(p)) == len(set(r[0] for r in calls(p))) == 9
    assert len({j['author'] for j in state['items']} | {j['reviewer'] for j in state['items']})==6
    assert state['executor_seat']['state']=='free' and native(state)['remaining']==0
    assert len(val.catalog(p)['runs'])==1
    print('PASS overlap',saw,'ordered siblings, 9 distinct operations, one fixed suite')
    val._stop(p)


if __name__=='__main__':
    exe, fixture, tools=(Path(s).resolve(strict=True) for s in sys.argv[1:])
    for enabled in (True, False):
        with val.validation_trial(exe, fixture, tools) as trial:
            exercise(trial, enabled)
