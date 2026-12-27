"""A project-bound SQLite log. No automatic creation, network or legacy imports."""
from __future__ import annotations
import datetime as dt
import hashlib
import json
from pathlib import Path
import re
import secrets
import sqlite3
import stat
from contextlib import contextmanager
from .schema import require, Rejected
from . import recovery

SCHEMA = 1
DDL = """
CREATE TABLE identity(id TEXT PRIMARY KEY, schema_version INTEGER NOT NULL);
CREATE TABLE tasks(id TEXT PRIMARY KEY COLLATE NOCASE, body TEXT NOT NULL);
CREATE TABLE offers(run TEXT PRIMARY KEY, client TEXT NOT NULL, model TEXT NOT NULL, announced TEXT NOT NULL);
CREATE TABLE resources(resource TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id), owner TEXT NOT NULL, ticket TEXT NOT NULL);
CREATE TABLE events(seq INTEGER PRIMARY KEY AUTOINCREMENT,task_id TEXT NOT NULL REFERENCES tasks(id),version INTEGER NOT NULL,
 action TEXT NOT NULL,state TEXT NOT NULL,client TEXT NOT NULL,run TEXT NOT NULL,model TEXT NOT NULL,at TEXT NOT NULL,
 UNIQUE(task_id, version));
CREATE TABLE receipts(request_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, response TEXT NOT NULL);
CREATE INDEX work_history ON events(task_id,seq);
"""


def now():
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec='milliseconds')


def encode(x):
    return json.dumps(x,ensure_ascii=False,sort_keys=True,separators=(',',':'),allow_nan=False)


def guard(p, directory=False):
    st=p.lstat()
    ok=stat.S_ISDIR(st.st_mode) if directory else stat.S_ISREG(st.st_mode) and st.st_nlink==1
    require(ok and not (getattr(st,'st_file_attributes',0)&0x400) and not p.is_symlink(),
            'UNSAFE_PATH','Expected an ordinary local directory or single-link file')


def evidence(root,task,ref):
    """Record only a short identifier and digest. Never return file contents."""
    parts=[task,*ref.split('/')]
    for segment in parts:
        require(re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._-]{0,95}',segment)
                and not segment.endswith('.') and '..' not in segment
                and not re.fullmatch(r'(?i:CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9])',segment.split('.')[0]),
                'BAD_EVIDENCE','Use simple file names inside evidence/<task_id>/')
    require(Path(ref).suffix.lower() in {'.txt','.md','.xml','.json','.csv','.log','.png','.patch','.diff'},
            'BAD_EVIDENCE','Unsupported evidence format')
    try:
        p=root/'evidence'
        guard(p,True)
        for part in parts[:-1]:
            p=p/part
            guard(p,True)
        p=p/parts[-1]
        guard(p)
        before=p.stat()
        require(0<before.st_size<=8*1024*1024,'BAD_EVIDENCE','Proof must be non-empty and at most 8 MiB')
        with p.open('rb') as f:
            data=f.read(8*1024*1024+1)
        guard(p)
        after=p.stat()
        require(before.st_ino==after.st_ino and before.st_mtime_ns==after.st_mtime_ns and
                len(data)==before.st_size==after.st_size,'EVIDENCE_DRIFT','File changed while being read')
        return {'ref':ref,'bytes':len(data),'sha256':hashlib.sha256(data).hexdigest()}
    except OSError:
        raise Rejected('BAD_EVIDENCE','Cannot read designated evidence file under this task') from None


class Store:
    def __init__(self, root):
        self.root=Path(root).absolute()
        self.directory=self.root/'state'
        self.marker=self.root/'ops'/'project.json'
        self.db=self.directory/'tasks.sqlite3'

    def init(self):
        guard(self.root,True)
        guard(self.marker.parent,True)
        self.directory.mkdir(exist_ok=True)
        guard(self.directory,True)
        require(not self.marker.exists() and not any(self.directory.iterdir()),
                'EXISTS','Refusing to replace a project marker or non-empty state directory')
        ident='km-'+secrets.token_hex(12)
        with self.db.open('xb'):
            pass
        cn=sqlite3.connect(self.db.as_uri()+'?mode=rw',uri=True)
        try:
            cn.executescript(DDL)
            cn.execute('INSERT INTO identity VALUES(?,?)',(ident,SCHEMA))
            cn.commit()
        finally:
            cn.close()
        with self.marker.open('x',encoding='utf8') as f:
            f.write(encode(dict(project_id=ident,schema=SCHEMA,format="workflow-local-v1"))+'\n')
        return ident

    @contextmanager
    def transaction(self, write=False):
        guard(self.root,True)
        guard(self.marker.parent,True)
        guard(self.marker)
        guard(self.directory,True)
        guard(self.db)
        for suffix in ('-journal','-wal','-shm'):
            side=self.db.with_name(self.db.name+suffix)
            try:
                guard(side)
            except FileNotFoundError:
                pass
        marker=json.loads(self.marker.read_text('utf8'))
        require(isinstance(marker,dict) and marker.get('schema')==SCHEMA
                and marker.get('format')=="workflow-local-v1"
                and re.fullmatch('km-[a-f0-9]{24}',str(marker.get('project_id',''))),
                'WRONG_PROJECT','Invalid project marker')
        cn=sqlite3.connect(self.db.as_uri()+'?mode=rw',uri=True,timeout=4,isolation_level=None)
        cn.row_factory=sqlite3.Row
        try:
            cn.execute('PRAGMA trusted_schema=OFF')
            cn.execute('PRAGMA foreign_keys=ON')
            cn.execute('PRAGMA synchronous=FULL')
            if not write:
                cn.execute('PRAGMA query_only=ON')
            cn.execute('BEGIN IMMEDIATE' if write else 'BEGIN')
            row=cn.execute('SELECT id,schema_version FROM identity').fetchall()
            require(len(row)==1 and tuple(row[0])==(marker['project_id'],SCHEMA),
                    'WRONG_PROJECT','Project identity mismatch. Do not initialize over existing state.')
            yield cn, marker['project_id']
            cn.commit()
        finally:
            cn.close()


def load_task(db,task_id):
    row=db.execute('SELECT body FROM tasks WHERE id=?',(task_id,)).fetchone()
    require(row is not None,'NOT_FOUND','Task not found')
    data=json.loads(row[0])
    require(task_id==data['task_id'],'TASK_CASE','Use the exact canonical task ID')
    return data


def resources(db,task_id=None):
    q='SELECT * FROM resources'
    return [dict(x) for x in (db.execute(q+' WHERE task_id=?',(task_id,)) if task_id else db.execute(q))]


def persist(db,t,action,client,run,model):
    t.update(version=t['version']+1,updated_at=now(),client=client)
    db.execute('INSERT INTO tasks VALUES (?,?) ON CONFLICT(id) DO UPDATE SET body=excluded.body',
               (t['task_id'],encode(t)))
    db.execute('INSERT INTO events(task_id,version,action,state,client,run,model,at) VALUES (?,?,?,?,?,?,?,?)',
               (t['task_id'],t['version'],action,t['state'],client,run,model,t['updated_at']))


def admin(store,action,task_id,version,reason,ticket=None,*,previous_run=None,target_run=None,project_id=None):
    """Operator-only recovery path. Never exposed in the MCP tool registry."""
    require(isinstance(reason,str) and 1<=len(reason.strip())<=300,'REASON','Record why recovery is safe')
    with store.transaction(True) as (db,project):
        require(project_id is None or project_id==project,'WRONG_PROJECT','Check the original project ID')
        t=load_task(db,task_id)
        require(t['version']==version,'STALE','Version changed')
        slots=resources(db,task_id)
        if action=='redirect':
            recovery.check_lost_offer(project,t,slots,previous_run,target_run)
            binding=recovery.recipient(db,project,target_run,now(),redirect=True)
            db.execute('DELETE FROM offers WHERE run=?',(previous_run,))
            t.update(target_run=target_run,binding=binding,redirected_from=previous_run)
        elif action=='release-stale':
            slot=next((x for x in slots if x['ticket']==ticket),None)
            require(slot and t['state']=='stopping','TICKET','Need a stopping task and verified ticket')
            db.execute('DELETE FROM resources WHERE ticket=? AND task_id=?',(ticket,task_id))
        elif action=='confirm-stop':
            require(not slots and t['state']=='stopping','STATE','Pause first and confirm all resources are free')
            t.update(state='paused',owner=None,target_run=None)
        elif action=='resume':
            require(not slots and t['state'] in ('blocked','paused'),'STATE','Only paused or blocked tasks can reopen')
            t.update(state='open',owner=None,target_run=None,blocker=None,submission=None)
        else:
            raise Rejected('COMMAND','Unknown admin operation')
        if not t.get('owner') and not t.get('target_run'):
            t.pop('binding',None)
        t.update(recovery_note=reason)
        persist(db,t,action,'operator','local','manual')
        return {key:t[key] for key in ('task_id','version','state')}
