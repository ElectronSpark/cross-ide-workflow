"""Run #58 in a fresh pilot. The optional full source is only read by the fixed adapter.

python -I -B -X utf8 checks/s79_validation.py EXE FIXTURE_EXE TOOLS_JSON [--full-root ROOT --commit SHA]
"""
import argparse
from contextlib import contextmanager
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import Pilot
from s4b_web import request
from s7_native import MARKER, calls, native

STEPS = ['scope', 'format', 'test', 'clippy', 'build', 'gui', 'diff', 'boundary', 'cleanup']


def _tools(tools):
    data = tools if isinstance(tools, dict) else json.loads(Path(tools).read_text(encoding='utf-8-sig'))
    return data.get('paths', data)


def _git(p, *args):
    # No Git operations here are allowed on user-provided roots.
    root = p.work / 'synthetic-source'
    assert p.synthetic and root.resolve() == p.source == p.work.resolve()/'synthetic-source'
    assert p.work.name.startswith('workflow-s7-pilot-validation-') and p.work.parent == Path(tempfile.gettempdir()).resolve()
    assert not root.is_symlink()
    env = {k:v for k,v in os.environ.items() if not k.startswith('GIT_')}
    env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)
    cmd = [p.tools['git'], '-c', 'user.name=Pilot', '-c', 'user.email=fixture@example.invalid',
           '-c', 'core.autocrlf=false', '-c', 'core.hooksPath='+str(p.work/'empty-hooks'), *args]
    return subprocess.run(cmd, cwd=root, capture_output=True, text=True, env=env, timeout=90,
                          check=True).stdout.strip()


def _main(failing=False, adjacent=False, cause=None):
    if cause not in (None, 'duplicate', 'other'):
        raise ValueError('不支持的合成对照')
    if cause is not None:
        failing = False
    result = 'x + 2' if failing else 'x + 1'
    number = 8 if adjacent else 4
    operation = 'next(next(8))' if cause == 'duplicate' else 'next(8)'
    comparison = '<' if cause == 'other' else '>'
    return f"""fn next(x: u32) -> u32 {{
    {result}
}}

fn main() {{
    println!("{{}}", next({number}));
}}

#[test]
fn regression() {{
    assert_eq!({operation}, 9);
}}

#[test]
fn adjacent() {{
    assert!(next({number}) {comparison} {number});
}}
"""


def _init_repo(p):
    _git(p, 'init', '--quiet')
    (p.source/'src').mkdir()
    (p.source/'Cargo.toml').write_text("""[package]
name = "workflow-host"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "workflow"
path = "src/main.rs"
""", encoding='ascii', newline='\n')
    (p.source/'Cargo.lock').write_text("""version = 4

[[package]]
name = "workflow-host"
version = "0.1.0"
""", encoding='ascii', newline='\n')
    ui = p.source/'crates/workflow-host/src/office.html'
    ui.parent.mkdir(parents=True)
    ui.write_text('<title>KMOrchestrator（KanaMemoryOrchestrator）· 本机协作工作台</title>'
                  '<body><button data-page="work">Work</button><section id="work"></section></body>\n',
                  encoding='utf8', newline='\n')


def revise(p, failing=False, adjacent=False, cause=None):
    assert p.synthetic and p.source == (p.work/'synthetic-source').resolve()
    path = p.source/'src/main.rs'
    assert not path.is_symlink() and path.resolve().is_relative_to(p.source)
    path.write_text(_main(failing, adjacent, cause), encoding='ascii', newline='\n')
    _git(p, 'add', '--', 'Cargo.toml', 'Cargo.lock', 'src/main.rs', 'crates/workflow-host/src/office.html')
    _git(p, 'commit', '--no-gpg-sign', '-qm', 'pilot regression' if failing else 'pilot change')
    assert not _git(p, 'status', '--porcelain')
    return _git(p, 'rev-parse', 'HEAD')


def configure(p, tools, commit, synthetic=True, *, reject=False):
    payload = json.dumps(dict(synthetic=synthetic, paths=_tools(tools))).encode('utf8')
    done = subprocess.run([p.exe, 'trust-validation', p.path, commit], cwd=p.work,
                          capture_output=True, input=payload, timeout=180)
    if reject:
        assert done.returncode != 0
        return
    assert done.returncode == 0, done.stderr.decode('utf8', 'replace')[:280]
    data = json.loads(done.stdout)
    assert data['ready'] and data['commit'] == commit and data['steps'] == STEPS
    assert data['synthetic'] == synthetic and 'tools' not in data and 'root' not in data
    return data


@contextmanager
def validation_trial(exe, fixture, tools, *, failing=False, source=None, commit=None):
    exe, fixture = [Path(f).resolve(strict=True) for f in (exe, fixture)]
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('请启用断言并指定独立编译的 checks/s7_fixture.rs')
    if source is not None and (not commit or failing):
        raise ValueError('完整仓仅可按指定提交只读验收')
    with tempfile.TemporaryDirectory(prefix='workflow-s7-pilot-validation-') as tmp:
        work = Path(tmp).resolve()
        (work/'fixture-only').write_text(MARKER, encoding='ascii')
        if source is None:
            root = work/'synthetic-source'
            root.mkdir()
        else:
            root = Path(source).resolve(strict=True)
        with patch.dict(os.environ, {'WORKFLOW_S7_TEST_ROOT':str(work)}):
            p = Pilot(exe, root, work, executor=fixture)
            p.request_timeout = 180
            p.synthetic, p.source, p.tools = source is None, root, _tools(tools)
            if p.synthetic:
                _init_repo(p)
                commit = revise(p, failing=failing)
            p.trust = configure(p, tools, commit, p.synthetic)
            try:
                p.start()
                assert p.status()['mode'] == 'pilot' and catalog(p)['trust'] == p.trust
                yield p
            finally:
                (work/'release-first').touch(exist_ok=True)
                p.kill()


def _read(p, op, actor=1, want=200, **fields):
    return p.call('team', dict(area='validation_query',body=dict(op=op,**fields)),actor,want).get('result')


def catalog(p):
    return _read(p,'catalog')


def preview(p, job, timeout_secs=600):
    return _read(p,'preview',job=job,profile='fixed',timeout_secs=timeout_secs,
                 until=int(time.time())+timeout_secs+900)


def approval_request(p, job, timeout_secs=600):
    check = preview(p,job,timeout_secs)
    assert check['ok'],check['issues']
    body = {k:check[k] for k in ['job','profile','timeout_secs','until','preview']}
    return request(p,'validation','authorize',reason='isolated verification',**body)


def authorize(p, job, timeout_secs=600):
    return p.call('team',approval_request(p,job,timeout_secs))['result']['approval']


def advance(p):
    from s7_native import scoped_budget
    (p.work/'release-first').touch(exist_ok=True)
    job = next(j for j in p.status()['items'] if j['state'] != 'done')
    scoped_budget(p,3,groups=[job['group']])
    deadline = time.monotonic()+180
    while True:
        state = p.status()
        current = next(j for j in state['items'] if j['id']==job['id'])
        if current['state']=='acceptance':
            break
        if state['issue'] or current['state'] in ('returned','blocked','uncertain') or time.monotonic()>deadline:
            raise AssertionError(('独验未完成',current['state'],current['phase'],len(calls(p))))
        time.sleep(.2)
    assert native(state)['pending'] is None and state['executor_seat']['state']=='free'
    return next(j for j in state['items'] if j['id']==job['id'])


def wait_result(p, approval, timeout=660):
    end=time.monotonic()+timeout
    last=None
    while time.monotonic()<end:
        rows=[r for r in catalog(p)['runs'] if r['approval']==approval]
        assert len(rows)<=1,'同一核准重复启动'
        if rows and rows[0]['status']!=last:
            last=rows[0]['status']
            print('validation',rows[0]['id'],'approval',approval,last,flush=True)
        if rows and rows[0]['status']!='running':
            return rows[0]
        time.sleep(.5)
    raise TimeoutError('原验证未结或未预扣')


def _stop(p):
    p.action('stop')
    assert p.p.wait(90)==0


def _check(record, passed):
    summary = [(s['kind'],s['code'],s['passed']) for s in record['steps']]
    assert record['trusted'] and record['unchanged'] and record['reclaimed'], (record['error'],summary)
    assert record['status']==('passed' if passed else 'failed') and not record['error']
    assert [s['kind'] for s in record['steps']]==STEPS
    for step in record['steps']:
        expected = passed or step['kind']!='test'
        assert step['passed']==expected and step['code']==(0 if expected else 101)
        assert step['plan']==record['plan']
        assert all(len(step[k])==64 for k in ('program','input','output'))


def _gate(p,approval,ready):
    gates=p.status()['team']['validation_gates']
    row,=[g for g in gates if g['approval']==approval]
    assert row['job']==1 and row['ready']==ready and not row['pending'] and row['reason']


def _cases(record,passed):
    cases=next(r for r in record['steps'] if r['kind']=='test')['cases']
    assert cases[sha256(b'regression').hexdigest()]==passed
    assert cases[sha256(b'adjacent').hexdigest()]


def _accept(p, job, want=200):
    p.call('command',dict(op='accept',id=job['id'],run=job['run'],attempt=job['attempt'],
                          request=str(uuid.uuid4())),want=want)


def exercise(p):
    p.action('new',title='original',detail='S7-A1')
    assert not p.status()['team']['validation_gates']
    p.issue(4)
    _read(p,'catalog',actor=4,want=409)
    req=approval_request(p,1)
    for key,value in [('command','echo test'),('root','../'),('steps',[]),('parallel',3),
                      ('preview','0'*64),('profile','shell'),('timeout_secs',7201)]:
        bad=dict(req,request=str(uuid.uuid4()),body=dict(req['body'],**{key:value}))
        p.call('team',bad,want=409)
    p.call('team',req,actor=4,want=409)
    assert not catalog(p)['approvals'] and not catalog(p)['runs']
    first=p.call('team',req)['result']['approval']
    assert p.call('team',req)['result']=={'replay':True}
    assert not catalog(p)['runs'] and not calls(p)
    p.action('pause')
    p.call('team',request(p,'validation','revoke',approval=first,reason='paused'))
    assert not preview(p,1)['ok']
    p.action('resume')
    approval=authorize(p,1)
    _gate(p,approval,False)
    assert not preview(p,1)['ok'] and not catalog(p)['runs']
    job=advance(p)
    _accept(p,job,409)
    old=wait_result(p,approval)
    _check(old,False)
    _gate(p,approval,False)
    _cases(old,False)
    assert len(calls(p))==3 and not _git(p,'status','--porcelain')
    _accept(p,job,409)
    _stop(p)
    p.start()
    assert catalog(p)['runs']==[old]
    assert not preview(p,1)['ok']
    fixed=revise(p)
    configure(p,p.tools,fixed)
    second=authorize(p,1)
    result=wait_result(p,second)
    _check(result,True)
    _gate(p,second,True)
    _cases(result,True)
    assert result['run']==job['run']==old['run'] and old['candidate']==result['candidate']
    assert result['commit']==fixed!=old['commit'] and result['tree']!=old['tree']
    assert len(calls(p))==3 and not _git(p,'status','--porcelain')
    assert len(catalog(p)['runs'])==2 and not preview(p,1)['ok']
    src=p.source/'src/main.rs'
    clean=src.read_bytes()
    try:
        src.write_bytes(clean+b'\n// dirty\n')
        configure(p,p.tools,fixed,reject=True)
        _accept(p,job,409)
        assert len(catalog(p)['runs'])==2
    finally:
        src.write_bytes(clean)
    assert not _git(p,'status','--porcelain')
    _accept(p,job)
    assert p.status()['items'][0]['state']=='done' and len(calls(p))==3
    _stop(p)
    print('PASS preapproval, strict API, cold reopen, failed test, repaired commit, drift, 3 synthetic calls')


def automatic(p,timeout=600):
    p.action('new',title='trusted commit',detail='S7-A1')
    approval=authorize(p,1,timeout)
    job=advance(p)
    result=wait_result(p,approval,timeout+90)
    _check(result,True)
    _gate(p,approval,True)
    assert result['commit']==p.trust['commit'] and result['run']==job['run']
    _stop(p)
    p.start()
    assert catalog(p)['runs']==[result]
    _accept(p,job)
    assert len(calls(p))==3 and p.status()['items'][0]['state']=='done'
    _stop(p)
    print('PASS automatic acceptance validation, cold signature, 3 synthetic calls, plan',result['plan'])


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe',type=Path)
    parser.add_argument('fixture',type=Path)
    parser.add_argument('tools',type=Path)
    parser.add_argument('--full-root',type=Path)
    parser.add_argument('--commit')
    a=parser.parse_args()
    print('host',sha256(a.exe.read_bytes()).hexdigest(),'fixture',sha256(a.fixture.read_bytes()).hexdigest())
    with validation_trial(a.exe,a.fixture,a.tools,failing=True) as p:
        exercise(p)
    with validation_trial(a.exe,a.fixture,a.tools) as p:
        automatic(p)
    if a.full_root is not None:
        with validation_trial(a.exe,a.fixture,a.tools,source=a.full_root,commit=a.commit) as p:
            automatic(p,timeout=3600)
