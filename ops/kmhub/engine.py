"""Small transactional state machine, one run per stdio connection."""
from __future__ import annotations
import hashlib
import json
import re
import secrets
import sqlite3
from . import VERSION, preflight, recovery
from .schema import require, validate, Rejected
from .storage import Store, encode, evidence, load_task, persist, resources, now

CLIENTS=('codex','claude','antigravity')
FIELDS=('task_id','title','scope','state','version','generation','owner','target_run','baseline','blocker','updated_at','client')
LOCKED=('active','offered','stopping','review')


def brief(t,db,project):
    return {**{k:t.get(k) for k in FIELDS},'recovery':recovery.diagnostics(db,project,t)}


def overlaps(a,b):
    return (a+'/').startswith(b+'/') or (b+'/').startswith(a+'/')


class Run:
    def __init__(self,store:Store,client:str):
        require(client in CLIENTS,'CLIENT','Unknown adapter')
        self.store=store
        self.client=client
        self.run='r-'+secrets.token_hex(12)
        self.model='unknown'
        self.mode='work'
        self.exposed=False
        self.packet=None
        self.review_task=None
        self.ident=None
        self.marker=None
        self.disqualified=False
        self.preflight_ok=False

    def call(self,name,args):
        try:
            result=self._dispatch(name,args)
        except (OSError,sqlite3.Error) as exc:
            if name in ('km_review_packet','km_review'):
                raise preflight.state_failure(exc) from None
            raise
        if name=='km_review_packet':
            # Never bind a candidate if even the preflight commit failed.
            self.packet=(result['task_id'],result['version'],result['proof']['sha256'])
            self.preflight_ok=True
        return result

    def _dispatch(self,name,args):
        # A negative isolation check is final, even on a malformed request.
        if name=='km_session' and type(args) is dict and args.get('context_clean') is False:
            self.disqualified=True
        validate(name,args)
        announce=args.get('availability')
        if name=='km_session':
            mode=args.get('mode',self.mode)
            require(not announce or mode=='work','REVIEW_ONLY','Review connections cannot advertise work')
            require(mode==self.mode or (not self.exposed and self.mode=='work'),
                    'FRESH_REQUIRED','Start a new clean session for independent review')
            require(mode=='review' or 'context_clean' not in args,
                    'ARGUMENTS','Use context_clean only in review mode')
            if mode=='review':
                require(not self.disqualified,'FRESH_REQUIRED','Use an independent context with no prior work history')
                require(self.mode=='review' or args.get('context_clean') is True,
                        'CONTEXT_CHECK','Check external context before setting context_clean=true. Stop if uncertain')
            self.mode=mode
            self.model=args.get('model',self.model)
        if self.mode=='review':
            require(not self.disqualified,'FRESH_REQUIRED','Start a clean review connection')
            require(name in ('km_status','km_session','km_review_packet','km_review'),
                    'REVIEW_ONLY','Review connections cannot access work history')
            if name=='km_review_packet':
                require(self.review_task in (None,args['task_id']),'FRESH_REQUIRED',
                        'Only one task per review connection')
                self.review_task=args['task_id']
                self.preflight_ok=False
            elif name=='km_review':
                # Refuse before any receipt/task lookup can reveal another task.
                require(self.packet and self.packet[:2]==(args['task_id'],args['version']),
                        'NEED_PACKET','Use the exact task and version from a verified review packet')
        elif name not in ('km_status','km_session'):
            require(name not in ('km_review','km_review_packet'),'REVIEW_ONLY','Use a clean review connection')

        write='request_id' in args
        relabel=name=='km_session' and 'model' in args and self.mode=='work' and self.exposed
        # Even work-mode status includes task counts and run-specific signals.
        if self.mode=='work':
            self.exposed=True
        with self.store.transaction(write or bool(announce) or relabel or name=='km_review_packet') as (db,project):
            require(self.ident in (None,project),'WRONG_PROJECT','Project changed on this connection')
            self.ident=project
            if self.mode=='work' and self.marker is None:
                self.marker=recovery.Marker(project,self.run)
            if write:
                key=args['request_id']
                fingerprint=hashlib.sha256(encode([self.run,name,args]).encode()).hexdigest()
                cached=db.execute('SELECT * FROM receipts WHERE request_id=?',(key,)).fetchone()
                if cached:
                    require(cached['fingerprint']==fingerprint,'DUPLICATE_ID','Action ID already used')
                    return dict(json.loads(cached['response']),replayed=True)
                if name=='km_review':
                    require(self.preflight_ok,'NEED_PACKET','Preflight must succeed before submitting')
                response=self.mutate(db,name[3:],args)
                db.execute('INSERT INTO receipts VALUES(?,?,?)',(key,fingerprint,encode(response)))
                return response
            reconnect = None
            if name=='km_session' and 'previous_run' in args:
                require(project==args['project_id'],'WRONG_PROJECT','Check the original project ID')
                task=load_task(db,args['task_id'])
                require(task['version']==args['version'],'STALE','Read the current offer')
                require(self.marker.binding is not None, 'TARGET_OFFLINE','Need a verified local marker')
                reconnect=recovery.prepare_candidate(db,project,task,resources(db,task['task_id']),
                    args['previous_run'],self.run,self.client,self.model,now())
            elif announce:
                db.execute('DELETE FROM offers WHERE run=? OR julianday(announced)<julianday(?,?)',
                           (self.run,now(),'-30 minutes'))
                if announce=='available':
                    db.execute('INSERT INTO offers VALUES(?,?,?,?)',(self.run,self.client,self.model,now()))
            elif relabel:
                # A model switch should neither renew nor create an offer.
                db.execute('UPDATE offers SET model=? WHERE run=?',(self.model,self.run))
            if name in ('km_status','km_session'):
                x=dict(ok=True,project_id=project,client=self.client,run_id=self.run,
                       mode=self.mode,model=self.model,service_version=VERSION,
                       limits='coordination only; no device, shell, publication or private data')
                if self.mode=='work':
                    x['presence_supported']=self.marker.binding is not None
                    x['counts']={r[0]:r[1] for r in db.execute("SELECT json_extract(body,'$.state'),count(*) FROM tasks GROUP BY 1")}
                    x['last_seq']=db.execute('SELECT coalesce(max(seq),0) FROM events').fetchone()[0]
                    x['my_signals']=[dict(r) for r in db.execute(
                        "SELECT id,json_extract(body,'$.state') AS state,json_extract(body,'$.version') AS version "
                        "FROM tasks WHERE json_extract(body,'$.owner')=? OR json_extract(body,'$.target_run')=?",
                        (self.run,self.run))]
                    if announce:
                        x['availability']=announce
                    if reconnect:
                        x['reconnect']=reconnect
                else:
                    x['context_check']='self_declared_clean'
                    x['preflight']='passed' if self.preflight_ok else 'required_on_packet'
                return x
            if name=='km_list':
                count=args.get('limit',30)
                params=[args.get('after_id','')]
                query='SELECT body FROM tasks WHERE id>?'
                if 'state' in args:
                    query+=" AND json_extract(body,'$.state')=?"
                    params.append(args['state'])
                tasks=[brief(json.loads(r[0]),db,project) for r in db.execute(query+' ORDER BY id LIMIT ?',params+[count+1])]
                offers=[]
                timestamp=now()
                for row in db.execute(
                    "SELECT run AS run_id,client,model,announced FROM offers WHERE "
                    +recovery.OFFER_WINDOW+" ORDER BY announced DESC", (timestamp,timestamp)):
                    seen=recovery.observe(project,row['run_id'])
                    # Keep self-registration visible to its own caller for diagnostics.
                    if seen=='present' or not recovery.tracking_supported():
                        offers.append(dict(row,presence=seen,is_self=row['run_id']==self.run))
                        if len(offers)==50:
                            break
                return dict(ok=True,handoff_candidates=offers,tasks=tasks[:count],next_id=tasks[count-1]['task_id'] if len(tasks)>count else None)
            if name=='km_events':
                params=[args.get('after',0)]
                query='SELECT * FROM events WHERE seq>?'
                if 'task_id' in args:
                    query+=' AND task_id=?'
                    params.append(args['task_id'])
                rows=[dict(r) for r in db.execute(query+' ORDER BY seq LIMIT ?',params+[args.get('limit',30)])]
                return dict(ok=True,events=rows,next_after=rows[-1]['seq'] if rows else params[0])
            t=load_task(db,args['task_id'])
            if name=='km_get':
                return dict(ok=True,task={k:v for k,v in t.items() if k!='binding'},
                            resources=resources(db,t['task_id']),recovery=recovery.diagnostics(db,project,t))
            if name=='km_review_packet':
                self.check_review(t)
                payload=t['submission']
                self.verify_proof(t)
                preflight.check_writable(db,self.store.root,t['task_id'])
                return dict(ok=True,**{k:t[k] for k in ('task_id','version','baseline','criteria')},
                            preflight=dict(state_write=True,evidence_write=True),
                            candidate=payload['candidate'],proof=payload['proof'])
            raise Rejected('UNKNOWN_TOOL','Unsupported operation')

    def check_review(self,t):
        require(t['state']=='review' and self.run not in t['contributors'],
                'NOT_REVIEWABLE','Task unavailable for independent review')
        if self.packet:
            require(self.packet[:2]==(t['task_id'],t['version']),'FRESH_REQUIRED','Only one candidate per review run')

    def verify_proof(self,t):
        old=t['submission']['proof']
        require(evidence(self.store.root,t['task_id'],old['ref'])==old,'EVIDENCE_DRIFT','Submitted evidence changed')

    def mutate(self,db,action,a):
        task=a['task_id']
        if action=='create':
            require(not db.execute('SELECT 1 FROM tasks WHERE id=?',(task,)).fetchone(),'EXISTS','Task already exists')
            scope=a['scope'].lower()
            require(re.fullmatch(r'[a-z0-9_-]+(?:/[a-z0-9_-]+)*',scope)
                    and scope.split('/')[0] in ('app','core','build','ops','demo'),
                    'SCOPE','Scope must use app/core/build/ops/demo with optional subpaths')
            t=dict(task_id=task,state='open',version=0,generation=0,owner=None,target_run=None,
                   scope=scope,title=a['title'],criteria=a['criteria'],baseline=a['baseline'],
                   contributors=[],blocker=None,submission=None,last_review=None)
        else:
            t=load_task(db,task)
            require(t['version']==a['version'],'STALE','Read the current task before retrying')
        current=t['state']
        slots=resources(db,task)
        if action in ('claim','accept'):
            if action=='claim':
                require(current=='open','STATE','Task is not open')
            else:
                require(current=='offered' and t['target_run']==self.run,'WRONG_TARGET','Offer belongs to another run')
            for r in db.execute('SELECT body FROM tasks WHERE id<>?',(task,)):
                other=json.loads(r[0])
                require(other['state'] not in LOCKED or not overlaps(t['scope'],other['scope']),
                        'SCOPE_BUSY','Overlapping scope is in use or under review')
            require(not slots,'BUSY','Check retained resources')
            t.update(state='active',owner=self.run,target_run=None,generation=t['generation']+1)
            t['binding']=self.marker.binding
            db.execute('DELETE FROM offers WHERE run=?',(self.run,))
            if self.run not in t['contributors']:
                t['contributors'].append(self.run)
        elif action=='pause':
            require(current in ('open','active','review','offered','blocked'),'STATE','Already stopped or closed')
            t.update(state='stopping' if t['owner'] else 'paused',target_run=None,blocker=a['reason'])
        elif action=='review':
            self.check_review(t)
            require(self.preflight_ok and self.packet==(task,t['version'],t['submission']['proof']['sha256']),
                    'NEED_PACKET','Read the minimal review packet first')
            self.verify_proof(t)
            proof=evidence(self.store.root,task,a['evidence'])
            require(proof['sha256']!=self.packet[2],'INDEPENDENCE','Provide independent evidence')
            t['last_review']=dict(run=self.run,proof=proof,verdict=a['verdict'],note=a['note'],
                                  candidate=t['submission']['candidate'],version=t['version'])
            if a['verdict']=='pass':
                t.update(state='done',owner=None)
            else:
                t.update(state='open',owner=None,submission=None)
        elif action!='create':
            require(t['owner']==self.run,'NOT_OWNER','Only the holding run can do this')
            if action=='resource':
                resource=a['resource']
                if a['action']=='acquire':
                    require(current=='active' and 'ticket' not in a,'STATE','Cannot acquire in this state')
                    require(not db.execute('SELECT 1 FROM resources WHERE resource=?',(resource,)).fetchone(),
                            'RESOURCE_BUSY','Resource reserved; timeout never releases it')
                    db.execute('INSERT INTO resources VALUES(?,?,?,?)',(resource,task,self.run,'t-'+secrets.token_hex(12)))
                else:
                    require(current in ('active','stopping'),'STATE','Cannot release in this state')
                    require(db.execute('DELETE FROM resources WHERE resource=? AND task_id=? AND owner=? AND ticket=?',
                        (resource,task,self.run,a.get('ticket'))).rowcount==1,'TICKET','Ticket mismatch')
            else:
                require(not slots,'BUSY','Release all tickets after actual cleanup first')
                require(current==('stopping' if action=='ack_stop' else 'active'),
                        'STATE','Only release or stop acknowledgement is valid while stopping')
                if action=='handoff':
                    require(a['target_run']!=self.run and re.fullmatch('r-[0-9a-f]{24}',a['target_run']),
                            'WRONG_TARGET','Need a different recipient run from km_status')
                    binding=recovery.recipient(db,self.ident,a['target_run'],now())
                    t.update(state='offered',owner=None,target_run=a['target_run'],handoff_note=a['note'],
                             binding=binding)
                elif action=='block':
                    t.update(state='blocked',owner=None,blocker=a['reason'])
                elif action=='ack_stop':
                    t.update(state='paused',owner=None)
                elif action=='submit':
                    proof=evidence(self.store.root,task,a['evidence'])
                    t.update(state='review',owner=None,submission=dict(run=self.run,proof=proof,
                             candidate=a['candidate'],note=a.get('note','')))
                else:
                    raise Rejected('UNKNOWN_TOOL','Unsupported action')
        if not t.get('owner') and not t.get('target_run'):
            t.pop('binding',None)
        persist(db,t,action,self.client,self.run,self.model)
        result=dict(ok=True,task_id=task,state=t['state'],version=t['version'],generation=t['generation'])
        if action=='resource':
            result['resources']=resources(db,task)
        if action=='submit':
            result['proof']=t['submission']['proof']
        return result
