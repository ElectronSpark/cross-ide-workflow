"""Local operator utilities. No listener, background jobs or calls to IDE APIs."""
import argparse
import json
from pathlib import Path
import sqlite3
import sys
import datetime as dt

OPS=Path(__file__).resolve().parent
sys.path.insert(0,str(OPS))
from kmhub.engine import brief
from kmhub.schema import Rejected, TOOLS, require, validate
from kmhub.storage import Store, admin, encode, guard, load_task, now, resources

STORE=Store(OPS.parent)


def report(action, task_id=None):
    with STORE.transaction() as (db,pid):
        if action=='check':
            require(db.execute('PRAGMA quick_check').fetchone()[0]=='ok','CHECK','SQLite check failed')
            require(not db.execute('PRAGMA foreign_key_check').fetchall(),'CHECK','Foreign key failure')
            return dict(ok=True,project_id=pid,tasks=db.execute('SELECT count(*) FROM tasks').fetchone()[0],
                        events=db.execute('SELECT count(*) FROM events').fetchone()[0],
                        resources=db.execute('SELECT count(*) FROM resources').fetchone()[0],tools=len(TOOLS))
        if action=='recovery':
            task=load_task(db,task_id)
            info=brief(task,db,pid)['recovery']
            result=dict(project_id=pid,task_id=task_id,state=task['state'],version=task['version'],
                        generation=task['generation'],owner=task.get('owner'),target_run=task.get('target_run'),
                        held=[r['resource'] for r in resources(db,task_id)],recovery=info)
            if (task['state']=='offered' and not result['owner'] and not result['held']
                    and info['role']=='target' and info['presence']=='missing'):
                result['reconnect_args']=dict(availability='available',project_id=pid,task_id=task_id,
                    version=task['version'],previous_run=task['target_run'])
            return result
        tasks=[brief(json.loads(r[0]),db,pid) for r in db.execute('SELECT body FROM tasks ORDER BY id')]
        slots=resources(db)
        if action=='snapshot':
            for slot in slots:
                slot.pop('ticket')
            records=[dict(r) for r in db.execute(
                'SELECT seq,task_id,action,state,version,client,at FROM events ORDER BY seq DESC LIMIT 300')]
            return dict(format='workflow-hub-board-v1',project_id=pid,created_at=now(),
                        tasks=tasks,resources=slots,events=records)
        return dict(project_id=pid,tasks=tasks,resources=slots)


def snapshot():
    data=report('snapshot')
    target=STORE.directory/'snapshots'
    target.mkdir(exist_ok=True)
    guard(target,True)
    name=target/dt.datetime.now().strftime('board-%Y%m%d-%H%M%S-%f.json')
    with name.open('x',encoding='utf8') as f:
        f.write(encode(data)+'\n')
    return {'snapshot':str(name),'tasks':len(data['tasks'])}


def review_brief(task_id):
    # This template must not touch the task store or copy any author context.
    validate('km_review_packet',dict(task_id=task_id))
    return (f'独立复核任务 {task_id}。先检查本会话是否接触过作者说明、开发历史或以往结论。'
            '如有或不确定，停止并说明需要全新上下文，不读件。不得读取工作清单、开发指令、历史或其他证据。'
            '确认干净后优先用项目专用终端工具，以下 TASK 已给出，ID 换为获告的项目编号，CLIENT 换为实际客户端。'
            f'在根目录运行 python -I -B -X utf8 ops/review_client.py {task_id} --project-id ID --client CLIENT --context-clean。'
            '保持进程及标准输入开放，可使用交互式终端，另开工具独立实测。它会自动核对身份、工具定义、预检并取包。'
            '按包内判据核对清单及候选原始字节，独立设计和执行测试。只在 evidence/本任务号/ 下新增独立脱敏证据，'
            '建议使用 audit-v加包内版本号.json。回原进程按三行输入 pass 或 revise、相对证据名、单行简短依据。'
            '退回时给可复现输入、预期与实测。只裁定一次，核实服务回执后回报。任何不确定结果都先停止，不重发。'
            '若直接使用原生专用新连接，则不要同时运行上述工具。'
            '第一次工具调用为 km_session(mode="review", context_clean=true)。'
            '核对项目、模式和运行号，禁止读取工作清单、事件或其他任务。'
            f'调用 km_review_packet(task_id="{task_id}")，确认 preflight.state_write 和 '
            'preflight.evidence_write 均为 true 后，只对包中指定的候选独立实测。'
            '取包不加其他参数。若预检未通过，只报错误码和所需协助。成功后在同一连接提交独立证据和裁定。'
            'km_review 参数为 '+ '、'.join(TOOLS['km_review']['inputSchema']['required'])+'。')


def main():
    ap=argparse.ArgumentParser(description=__doc__,allow_abbrev=False)
    sub=ap.add_subparsers(dest='action',required=True)
    for op in ('init','check','list','snapshot','tools'):
        sub.add_parser(op)
    for op in ('recovery','review-brief'):
        sub.add_parser(op,allow_abbrev=False).add_argument('task_id')
    for op in ('release-stale','confirm-stop','resume','redirect'):
        a=sub.add_parser(op,allow_abbrev=False)
        a.add_argument('task_id')
        a.add_argument('--version',required=True,type=int)
        a.add_argument('--reason',required=True)
        if op=='release-stale':
            a.add_argument('--ticket',required=True)
        if op=='redirect':
            a.add_argument('--project-id',help='Refuse if the project changed since the offer was verified')
            a.add_argument('--previous-run',required=True)
            a.add_argument('--target-run',required=True)
        a.add_argument('--confirmed',action='store_true',required=True,help='Only after independent manual confirmation')
    opts=ap.parse_args()
    action=opts.action
    try:
        if action=='init':
            from bootstrap import initialize
            data={'project_id':initialize()}
        elif action=='snapshot':
            data=snapshot()
        elif action in ('list','check','recovery'):
            data=report(action,getattr(opts,'task_id',None))
        elif action=='review-brief':
            print(review_brief(opts.task_id))
            return 0
        elif action=='tools':
            data=list(TOOLS.values())
        else:
            data=admin(STORE,action,opts.task_id,opts.version,opts.reason,getattr(opts,'ticket',None),
                       previous_run=getattr(opts,'previous_run',None),target_run=getattr(opts,'target_run',None),
                       project_id=getattr(opts,'project_id',None))
        print(json.dumps(data,ensure_ascii=False,indent=2))
        return 0
    except Rejected as e:
        print(e.code,str(e),file=sys.stderr)
    except (sqlite3.Error,ValueError,OSError):
        print('State unavailable. Check permissions, project identity and SQLite health.',file=sys.stderr)
    return 2


if __name__=='__main__':
    sys.exit(main())
