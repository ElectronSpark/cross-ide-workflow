"""S7.6 HTTP regressions. Fresh pilot only. No real providers or production files."""
import sys
import time
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s4b_web import request


def center(p):
    return p.status()['team']['command_center']


def post(p, op, want=200, actor=1, **kw):
    cmd=request(p,'command_center',op,**kw)
    return p.call('team',cmd,actor,want).get('result')


def check_advice(p, job, kind, question):
    before = p.status()
    advice = before['team']['command_center']['next'][str(job)]
    assert advice['kind'] == kind
    assert all(advice[k] and advice[k] in advice['text'] for k in ('stage','reason','owner','action'))
    assert post(p, 'ask', job=job, text=question)['linked'] is None
    after = p.status()
    turn = after['team']['command_center']['turns'][-1]
    assert turn['job'] == job and turn['answer'].endswith(advice['text'])
    assert '操作 0' not in turn['answer'] and '第 0 次' not in turn['answer']
    assert before['items'] == after['items'] and before['executor_seat'] == after['executor_seat']
    assert before['team']['gateway']['codex'] == after['team']['gateway']['codex']
    return advice


def check_duplicate(p, original, op, **fields):
    before = p.status()
    cmd = request(p, 'command_center', op, **fields)
    for _ in range(2):
        reply = p.call('team', cmd, want=409)
        assert reply['error'] == f'已有同一事项，查看关联原单 #{original}'
    after = p.status()
    assert before['items'] == after['items']
    assert before['team']['version'] == after['team']['version']
    assert before['team']['command_center'] == after['team']['command_center']
    assert not after['team']['gateway']['codex']['used']


def check(p):
    assert not center(p)['turns']
    assert len(p.status()['team']['portfolio']['rows'])>=21
    p.action('new',title='test brand',detail='rename ONLY')
    first,=center(p)['requests']
    assert first['active'] and first['kind']=='dispatch' and first['affected']==[1]
    assert center(p)['requests']==[first] and not p.status()['team']['gateway']['codex']['used']
    p.issue(4)
    assert 'command_center' not in p.view(4)
    post(p,'ask',409,4,job=1,text='progress')
    post(p,'ask',409,job=2,text='unknown')
    cmd=request(p,'command_center','ask',job=1,text='为什么卡住？')
    p.call('team',cmd)
    assert p.call('team',cmd)['result']=={'replay':True}
    assert len(center(p)['turns'])==1
    post(p,'ask',job=1,text='目标和要求')
    assert 'rename ONLY' in center(p)['turns'][-1]['answer']
    assert len(p.status()['items'])==1
    stale = request(p, 'command_center', 'task', job=1, text='run', title='new')
    p.action('pause')
    assert not any(r['active'] for r in center(p)['requests'])
    assert center(p)['next']['1']['kind'] == 'paused'
    assert '版本冲突' in p.call('team', stale, want=409)['error']
    post(p,'task',409,job=1,text='run',title='new')
    post(p,'analysis',409,job=1,text='compare')
    assert len(p.status()['items']) == 1 and len(center(p)['turns']) == 2
    check_advice(p, 1, 'paused', '暂停时为什么卡住？')
    p.action('resume')
    post(p,'analysis',job=1,text='compare')
    post(p, 'ask', job=1, text='最近结果？')
    check_duplicate(p, 2, 'analysis', job=1, text='compare')
    q=p.status()['items'][-1]
    assert q['id']==2 and '为什么卡住' in q['detail'] and 'rename ONLY' not in q['detail']
    post(p,'task',job=1,text='fresh goal\r\nonly',title='goal')
    assert len(p.status()['items'])==3 and center(p)['turns'][-1]['linked']==3
    check_duplicate(p, 3, 'task', job=1, title='goal', text='fresh goal\nonly')
    check_duplicate(p, 3, 'task', job=2, title='renamed', text='fresh goal\r\nonly')
    print('S78D-08: pause and stale writes blocked, local query, original #2/#3, unchanged replay')
    assert not p.status()['team']['gateway']['codex']['used']
    rows=center(p)['requests']
    assert len(rows)==3 and rows[0]==first and len({r['key'] for r in rows})==3
    bundle,=center(p)['bundles']
    assert bundle['ids']==[1,2,3] and bundle['affected']==[1,2,3]
    assert rows[0]['route']==['执行岗','工作线','总协调','用户']
    post(p,'reference',409,key=first['key'],decision=42,revision=1,reason='invented')
    assert not center(p)['requests'][0]['references']
    print('C: one common cause, three distinct applications, no invented decision')
    post(p,'task',job=1,text='extra',title='another')
    post(p,'task',job=1,text='untouched',title='last')
    rows=center(p)['requests']
    answers=[dict(key=row['key'],choice=c,reason=c) for row,c in
             zip(rows,['approve','defer','reject','explain'])]
    answers[0].update(limit=3,until=int(time.time())+600)
    for bad in [answers+[answers[0]],answers+[dict(answers[0],key='wrong')],
                [dict(answers[0],limit=31)], [dict(answers[1],until=0)], []]:
        post(p,'ballot',409,answers=bad)
        assert not center(p)['answers']
    body=request(p,'command_center','ballot',answers=answers)
    stale=request(p,'command_center','ballot',answers=[answers[1]])
    assert p.call('team',body)['result']==dict(answers=[1,2,3,4],activated=False)
    p.call('team',stale,want=409)
    assert p.call('team',body)['result']=={'replay':True}
    p.call('team',dict(body,body=stale['body']),want=409)
    assert [r['choice'] for r in center(p)['answers']]==[r['choice'] for r in answers]
    assert [r['approval'] for r in center(p)['requests']] == [
        'activate', 'defer', 'reject', 'approval', 'approval']
    advice = center(p)['next']
    assert [advice[str(n)]['kind'] for n in range(1, 6)] == [
        'activate', 'defer', 'reject', 'approval', 'approval']
    assert not p.status()['team']['gateway']['codex']['used']
    print('D: four different answers, fifth unchanged, atomic failure, conflict and replay')
    notices=center(p)['notices']
    assert len(notices)==9 and center(p)['unread']==9
    post(p,'read',409,4,ids=[1])
    post(p,'read',409,ids=[1,10])
    read=request(p,'command_center','read',ids=[1,1,2])
    assert p.call('team',read)['result']['marked']==2
    version=p.status()['team']['version']
    assert post(p,'read',ids=[1,2])['unchanged']
    assert p.status()['team']['version']==version and center(p)['unread']==7
    trace=center(p)['audit']
    assert trace['ok'] and trace['count']>=13 and len(trace['head'])==64
    assert not trace['operations'] and trace['imported']==0
    assert center(p)['audit']==trace
    old=center(p)['turns']
    p.action('stop')
    assert p.p.wait(15)==0
    p.start()
    assert center(p)['turns']==old and len(center(p)['answers'])==4
    current=[r for r in center(p)['requests'] if r['active']]
    assert len(current)==5 and not {r['key'] for r in rows}.intersection(r['key'] for r in current)
    post(p,'ballot',409,answers=answers)
    assert p.call('team',read)['result']=={'replay':True}
    assert center(p)['unread']==12 and center(p)['notices'][0]['read']
    post(p,'read',ids=[n['id'] for n in notices])
    assert center(p)['unread']==5
    print('F: offline backlog, duplicate reads, restart, stale selection, no extra dispatch')
    assert center(p)['audit']['ok'] and center(p)['audit']['count']==trace['count']+5
    assert all(r['approval'] == 'approval' for r in current)
    p.action('new', title='同组两单', detail='- 甲\n- 乙')
    row, = [r for r in center(p)['requests'] if r['active'] and r['group'] == 6]
    assert row['affected'] == [6, 7] and row['approval'] == 'approval'
    first = check_advice(p, 6, 'approval', '现在进展如何？')
    assert first['request'] == row['id'] and first['key'] == row['key']
    assert '未领取' in first['stage']
    assert '#6' in check_advice(p, 7, 'waiting', '下 一 步？')['reason']
    print('G: verified history retained, cold restart has only five new requests')
    print('B: stable requests, pause, separate scopes, no dispatch, restart invalidates old applications')
    print('A: rights, scoped history, read-only answer, replay, command, analysis, restart')
    p.action('stop')
    assert p.p.wait(15)==0


if __name__=='__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    with trial(Path(sys.argv[1]).resolve(strict=True)) as pilot:
        check(pilot)
