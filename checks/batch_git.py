"""Trusted local Git adapter to workflow-batch. Never pushes, fetches a URL, or runs PR commands."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import uuid
import http.client


def require(value, msg):
    if not value:
        raise ValueError(msg)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def git(root, *args, data=None, conflict=False, binary=False):
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith('GIT_')}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', GIT_ATTR_NOSYSTEM='1',
               GIT_TERMINAL_PROMPT='0', GIT_ALLOW_PROTOCOL='file', GIT_NO_REPLACE_OBJECTS='1',
               GIT_AUTHOR_DATE='2001-01-01T00:00:00Z', GIT_COMMITTER_DATE='2001-01-01T00:00:00Z')
    proc = subprocess.run(['git', '-c', 'core.hooksPath=/dev/null', '-c', 'core.fsmonitor=false',
                           '-c', 'core.autocrlf=false', '-c', 'user.name=Integration',
                           '-c', 'user.email=fixture@example.invalid', *args], input=data, cwd=root,
                          capture_output=True, env=env, timeout=120)
    if conflict and proc.returncode == 1:
        return None
    require(proc.returncode == 0, 'Git precondition failed: '+args[0])
    return proc.stdout if binary else proc.stdout.decode('utf-8').strip()


def oid(value):
    require(type(value) is str and re.fullmatch('(?:[0-9a-f]{40}|[0-9a-f]{64})',value), 'object ID')
    return value


def provision(source, destination, base, jobs):
    """One new offline copy, with distinct branches that agents can use concurrently."""
    require(source.is_dir() and source.resolve()==source and not destination.exists(), 'fresh lab required')
    destination = destination.resolve()
    require(not destination.is_relative_to(source) and not str(source).startswith(('//',chr(92)*2)), 'local only')
    require(0<len(jobs)<=16 and len(set(jobs))==len(jobs) and
            all(type(j) is int and j>0 for j in jobs), 'distinct jobs')
    oid(base)
    destination.mkdir()
    repo = destination/'repo'
    git(destination,'clone','--template=','--no-checkout','--no-local','--',str(source),str(repo))
    git(repo,'remote','remove','origin')
    require(git(repo,'rev-parse','--verify',base+'^{commit}')==base, 'wrong base')
    for job in jobs:
        git(repo,'worktree','add','-b','ticket-'+str(job),str(destination/str(job)),base)
    return repo


def probe(repo, base, changes, ids, checker, suite, timeout):
    """Assemble a prospective merge without touching any developer working tree."""
    current = base
    for pr in ids:
        head = changes[pr]
        tree = git(repo,'merge-tree','--write-tree',current,head,conflict=True)
        if tree is None:
            return dict(prs=ids, commit=None, merge=False, test=None,
                        proof=sha((current+' '+head+' conflict').encode()))
        current = oid(git(repo,'commit-tree',oid(tree),'-p',current,'-p',head,
                          data=f'Integrate local PR {pr}\n'.encode()))
    require(sha(checker.read_bytes())==suite, 'changed suite')
    with tempfile.TemporaryDirectory(prefix='integration-test-') as tmp:
        work = Path(tmp).resolve()/'snapshot'
        git(repo,'worktree','add','--detach',str(work),current)
        try:
            # Only a locally reviewed, pinned checker can choose the test commands.
            child = subprocess.run([sys.executable,'-I','-B',str(checker)],cwd=work,
                                   env={k:v for k,v in os.environ.items() if k.upper() in
                                        {'PATH','SYSTEMROOT','WINDIR','COMSPEC','TEMP','TMP','PATHEXT',
                                         'PROGRAMFILES','PROGRAMFILES(X86)','PROGRAMDATA','USERPROFILE','HOME','LOCALAPPDATA','APPDATA',
                                         'CARGO_HOME','RUSTUP_HOME','NODE_PATH'}},
                                   stdin=subprocess.DEVNULL, capture_output=True,timeout=timeout)
            require(child.returncode in (0,10),'test environment unavailable')
            require(git(work,'rev-parse','HEAD')==current and not git(work,'status','--porcelain'),
                    'test changed the tested checkout')
            require(sha(checker.read_bytes())==suite,'checker changed')
            proof=sha(current.encode()+suite.encode()+bytes([child.returncode])+child.stdout+b'\0'+child.stderr)
            return dict(prs=ids,commit=current,merge=True,test=child.returncode==0,proof=proof)
        finally:
            git(repo,'worktree','remove','--force',str(work))


def integrate(bin_path, repo, batch, checker, timeout=240, suite=None):
    """Only for trusted local revisions. The controller never executes manifest text."""
    require(repo.is_dir() and repo.resolve()==repo and (repo/'.git').is_dir(), 'local repository required')
    require(not git(repo,'remote'), 'use an offline copy')
    require(0 < len(batch['changes']) <= 16, 'invalid count')
    checker=checker.resolve(strict=True)
    require(not checker.is_relative_to(repo) and checker.is_file(), 'checker must be external')
    require(sha(checker.read_bytes())==suite, 'explicit suite pin required')
    base=oid(batch['base'])
    changes={c['pr']:oid(c['head']) for c in batch['changes']}
    for key in [base,*changes.values()]:
        require(git(repo,'rev-parse','--verify',key+'^{commit}')==key, 'not a local commit')
        if key!=base:
            require(git(repo,'merge-base',base,key)==base,'head must include frozen base')
    with subprocess.Popen([bin_path.resolve(strict=True)], text=True, encoding='utf8',
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as worker:
        try:
            message=dict(version=1, suite=suite, batch=batch)
            for _ in range(129):
                worker.stdin.write(json.dumps(message)+'\n')
                worker.stdin.flush()
                line=worker.stdout.readline()
                require(line, 'integration blocked, inspect the runner error')
                reply=json.loads(line)
                if 'report' in reply:
                    require(worker.wait(timeout=10)==0,'invalid result')
                    # A private ref keeps the candidate reachable. Never update a developer branch.
                    target='refs/workflow/candidates/'+reply['id']
                    tip=oid(reply['report']['tip'])
                    known=git(repo,'for-each-ref','--format=%(objectname)',target)
                    if not known:
                        git(repo,'update-ref',target,tip,'0'*len(tip))
                    else:
                        require(known==tip,'unstable candidate')
                    return reply
                message=probe(repo,base,changes,reply['probe'],checker,suite,timeout)
            raise RuntimeError('probe limit')
        finally:
            if worker.poll() is None:
                worker.kill()
                worker.wait()


def revise(repo, report, pr, destination):
    """Start a new branch on the successful batch; leave failed hunks for the owning agent."""
    require(pr in report['excluded'] and not destination.exists(), 'not excluded or destination exists')
    require(type(pr) is int and pr > 0 and not git(repo,'remote'), 'private branch only')
    tip=oid(report['tip'])
    require(tip in git(repo,'for-each-ref','--format=%(objectname)','refs/workflow/candidates').splitlines(), 'untested tip')
    change=next(c for c in report['batch']['changes'] if c['pr']==pr)
    require(not set(change.get('needs',[])).intersection(report['excluded']), 'unresolved prerequisite')
    head=oid(change['head'])
    require(git(repo,'rev-parse',tip+'^{commit}')==tip, 'missing merged base')
    # The original commit is not rebased or force-pushed. Restore the delta with a three-way apply.
    base=oid(report['batch']['base'])
    patch=git(repo,'diff','--no-ext-diff','--no-textconv','--binary',base,head,binary=True)
    git(repo,'worktree','add','-b',f'revise-{pr}-{tip[:12]}-{head[:8]}',str(destination),tip)
    if patch:
        git(destination,'apply','--3way','--index','-',data=patch,conflict=True)
    return git(destination,'status','--porcelain')


def publish(home, root, proof):
    """Explicit local opt-in. No credential enters the test runner, arguments or evidence."""
    cfg=json.loads((home/'config.json').read_text(encoding='utf8'))
    require(root.resolve()==Path(cfg['root']).resolve() and cfg['mode'] in ('pilot','selfhost'), 'office mismatch')
    headers={'X-Workflow-Access':cfg['access'],'Origin':f"http://127.0.0.1:{cfg['port']}",
             'Content-Type':'application/json'}

    def call(endpoint, body=None):
        con=http.client.HTTPConnection('127.0.0.1', cfg['port'],timeout=30)
        try:
            con.request('GET' if body is None else 'POST','/api/'+endpoint,
                        None if body is None else json.dumps(body,separators=(',',':')).encode(),headers)
            response=con.getresponse()
            require(response.status==200,'office rejected report, retain local evidence and inspect')
            return json.load(response)
        finally:
            con.close()

    state=call('status')
    require(Path(state['root']).resolve()==root.resolve() and state['mode']==cfg['mode']
            and 'integration' in state['team'],'office binding changed')
    headers['X-Workflow-Token']=state['token']
    body=dict(op='record', reason='已复核来源的本地专用批次，按固定套件自动回传',id=proof['id'],report=proof['report'])
    return call('team',dict(area='integration',expected=state['team']['version'],
                            request=str(uuid.uuid4()),body=body))['result']


def process(args, manifest):
    raw=manifest.read_bytes()
    require(len(raw)<65536, 'batch too large')
    batch=json.loads(raw)
    # A bound delivery must start from a local commit of the declared project.
    if args.office:
        require(args.project and git(args.project,'rev-parse','--verify',oid(batch['base'])+'^{commit}')
                ==batch['base'],'wrong source')
    proof=integrate(args.engine, args.repo.resolve(),batch,args.checker,args.timeout,args.pin)
    target=args.out/(proof['id']+'.json')
    if not target.exists():
        with target.open('x',encoding='utf8') as f:
            json.dump(proof,f,separators=(',',':'))
    else:
        prior=json.loads(target.read_bytes())
        for k in ['id','report']:
            require(k in prior, 'incomplete report')
        # Logs can contain durations. Never replace earlier observations for the same batch.
        def key(p):
            return (p['id'],{k:v for k,v in p['report'].items() if k!='attempts'},
                    [(a['prs'],a['commit'],a['outcome']) for a in p['report']['attempts']])
        require(key(prior)==key(proof),'result drift, inspect original')
        proof=prior
    if args.office:
        result=publish(args.office,args.project,proof)
        print('office issue',result.get('issue'))
    print('report',proof['id'], 'passed',proof['report']['passed'],'held',proof['report']['excluded'],flush=True)
    return proof


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    sub=parser.add_subparsers(dest='op',required=True)
    branch=sub.add_parser('branches')
    branch.add_argument('source',type=Path)
    branch.add_argument('destination',type=Path)
    branch.add_argument('base')
    branch.add_argument('jobs',nargs='+',type=int)
    repair=sub.add_parser('revise')
    repair.add_argument('repo',type=Path)
    repair.add_argument('report',type=Path)
    repair.add_argument('pr',type=int)
    repair.add_argument('destination',type=Path)
    for op in ['run','watch']:
        run=sub.add_parser(op)
        for name in ['repo','engine','checker','input','out']:
            run.add_argument('--'+name,required=True,type=Path)
        run.add_argument('--pin',required=True)
        run.add_argument('--timeout',type=int,default=1200)
        run.add_argument('--office',type=Path)
        run.add_argument('--project',type=Path)
        if op=='watch':
            run.add_argument('--seconds',type=int,required=True)
    args=parser.parse_args()
    if args.op=='branches':
        provision(args.source.resolve(),args.destination.resolve(),args.base,args.jobs)
    elif args.op=='revise':
        report=json.loads(args.report.read_bytes())
        repo=args.repo.resolve()
        require(re.fullmatch('[0-9a-f]{64}',report['id']) and
                git(repo,'rev-parse','--verify','refs/workflow/candidates/'+report['id'])==report['report']['tip'],
                'unknown candidate')
        print(revise(repo,report['report'],args.pr,args.destination.resolve()))
    else:
        require(args.timeout>0 and args.out.is_dir(),'invalid timeout or missing output directory')
        if args.op=='run':
            if process(args,args.input)['report']['excluded']:
                raise SystemExit(10)
            return
        require(0<args.seconds<=86400 and args.input.is_dir() and args.out.resolve()!=args.input.resolve(),
                'separate trusted inbox and bounded window required')
        end=time.monotonic()+args.seconds
        seen=set()
        failed=False
        while time.monotonic()<end:
            for f in sorted(args.input.glob('*.json')):
                if f in seen:
                    continue
                require(f.is_file() and not f.is_symlink(),'only atomically deposited files')
                seen.add(f)
                try:
                    failed=bool(process(args,f)['report']['excluded']) or failed
                except (OSError,ValueError,RuntimeError,KeyError,TypeError,subprocess.SubprocessError):
                    print('blocked',f.name,flush=True)
                    failed=True
            time.sleep(1)
        if failed:
            raise SystemExit(10)


if __name__=='__main__':
    main()
