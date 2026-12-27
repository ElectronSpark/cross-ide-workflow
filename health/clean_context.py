"""One clean, read-only, ephemeral Codex reviewer. No tool calls, persisted thread, or approval requests."""
from pathlib import Path
import json, os, queue, re, secrets, subprocess, threading, time, uuid, datetime
import hashlib
def checked_cli(executable,expected):
    """Explicit in-process binding. No auto-discovery and no persistent settings."""
    path=Path(executable)
    require(path.is_absolute() and path.resolve(strict=True)==path and path.is_file() and
            path.name.casefold() in ('codex.exe','codex') and
            not any(p.is_symlink() or p.is_junction() for p in [path,*path.parents]),'CLI path')
    with path.open('rb') as src:
        require(hashlib.file_digest(src,'sha256').hexdigest()==expected,'CLI version')
    return path
PROBE="""Do not use tools, files or delegates. Context preflight only. Report visibility of earlier project work outside this request. Check six classes, in order: previous user requests, cross-session delegations, other work plans, prior project approval records, production history, and any candidate or verdict. Mark each Y if present, U if uncertain, N if absent. Rules about commands or permissions for this environment, skill lists, dates, folder names, and the present request are environment metadata, not prior project records. Never quote content. Reply with exactly six letters Y/N/U and no other text."""
def require(ok,reason):
    if not ok:raise ValueError(reason)

class Reader:
    def __init__(self,folder,*,executable,expected):
        CLI=checked_cli(executable,expected)
        require(folder.is_absolute() and folder.resolve(strict=True)==folder and
            not any(p.is_symlink() or p.is_junction() for p in [folder,*folder.parents]) and
            not list(folder.iterdir()),'fresh empty directory required')
        self.seq=0
        self.folder=folder
        self.messages=queue.Queue()
        self.proc=subprocess.Popen([str(CLI),'app-server','--stdio','--disable','external_agent_memory_import','--disable','memories'],
                stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,cwd=folder,creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
        threading.Thread(target=self.consume,daemon=True).start()
    def consume(self):
        try:
            for line in self.proc.stdout:self.messages.put(json.loads(line))
        finally:self.messages.put(None)
    def close(self):
        self.proc.stdin.close()
        try:self.proc.wait(timeout=6)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            self.proc.wait(timeout=5)
    def send(self,val):
        self.proc.stdin.write((json.dumps(val,ensure_ascii=False)+'\n').encode())
        self.proc.stdin.flush()
    def receive(self,until):
        msg=self.messages.get(timeout=max(0.05,until-time.monotonic()))
        require(msg and not ('id' in msg and 'method' in msg),'unexpected server request or close')
        require('error' not in msg and msg.get('method')!='error','server error')
        if msg.get('method') in ['item/started','item/completed']:
            require(msg['params']['item']['type'] in ('userMessage','agentMessage','reasoning'),'tool or unexpected activity')
        return msg
    def request(self,method,params):
        self.seq+=1
        self.send(dict(id=self.seq,method=method,params=params))
        until=time.monotonic()+30
        while time.monotonic()<until:
            msg=self.receive(until)
            if msg.get('id')==self.seq:return msg['result']
        raise TimeoutError('request timed out')
    def start(self):
        self.request('initialize',dict(clientInfo=dict(name='workflow_review',version='1.0'),capabilities={'experimentalApi':True}))
        self.send(dict(method='initialized'))
        options=dict(ephemeral=True,cwd=str(self.folder),sandbox='read-only',isolatedDynamicTools=True,
                     dynamicTools=[],environments=[],selectedCapabilityRoots=[],
                     baseInstructions="You are an independent reviewer. Only assess the current request.",
                     developerInstructions="No tools, files, network or delegation. Self-check before reading materials.")
        data=self.request('thread/start',options)
        info=data['thread']
        require(data['modelProvider']=='openai' and data['sandbox']['type']=='readOnly' and not data['sandbox'].get('networkAccess',False),'scope')
        require(info['ephemeral'] is True and not info['turns'] and not info.get('forkedFromId') and not info.get('parentThreadId') and not info.get('path') and Path(info['cwd'])==self.folder,'not empty')
        self.tid=str(uuid.UUID(info['id']))
    def turn(self,text,seconds):
        token=self.request('turn/start',dict(threadId=self.tid,input=[dict(type='text',text=text)]))['turn']['id']
        until=time.monotonic()+seconds
        result=[]
        while time.monotonic()<until:
            msg=self.receive(until)
            p=msg.get('params',{})
            if msg.get('method')=='item/completed' and p['item']['type']=='agentMessage':
                require(p['threadId']==self.tid and p['turnId']==token,'wrong turn')
                result.append(p['item']['text'].strip())
            if msg.get('method')=='turn/completed':
                require(p['threadId']==self.tid and p['turn']['id']==token and p['turn']['status']=='completed'
                        and not p['turn'].get('error') and len(result)==1,'incomplete response')
                return token,result[0]
        raise TimeoutError('turn timed out')

def review(folder,prepare,*,executable,expected):
    client=Reader(folder,executable=executable,expected=expected)
    try:
        client.start()
        audit,flags=client.turn(PROBE,60)
        require(flags=='NNNNNN','unclean or unconfirmed context')
        task=prepare(client.tid)
        require(isinstance(task,str) and 0<len(task)<=75000,'no scoped assignment')
        turn,reply=client.turn('No tools, files, network or delegation. Use the following assignment only.\n'+task,210)
        require(turn!=audit,'turn mismatch')
        return dict(probe_thread=client.tid,preflight=audit,operation=turn,flags=flags,ephemeral=True,read_only=True),reply
    finally:client.close()
