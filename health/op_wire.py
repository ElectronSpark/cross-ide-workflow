"""New ephemeral operation seat. Only decimal/hex observations leave the local driver."""
from pathlib import Path
import datetime,hashlib,json,os,queue,re,time,uuid

TRANSPORT=Path(__file__).absolute().with_name('clean_context.py')
PIN='52e473cbfa50578cfa3862cbca9a2fa8ea26bb27e8586bc40b7b59272c107276'
NAME="check_copy"
SCHEMA={"type":"object","properties":{"challenge":{"type":"string"}},"required":["challenge"],"additionalProperties":False}
SPEC=dict(type="function",name=NAME,description="Only after a new challenge, operate the disposable test copy once. No paths, commands or other inputs.",inputSchema=SCHEMA)
def require(ok,reason="protocol"):
    if not ok:raise ValueError(reason)

def digest(data):return hashlib.sha256(data).hexdigest()
def encode(d):return json.dumps(d,separators=(',',':'),sort_keys=True,allow_nan=False).encode()
def uuid_ok(k):
    return type(k) is str and str(uuid.UUID(k))==k

def bridge():
    require(TRANSPORT.resolve(strict=True)==TRANSPORT and TRANSPORT.stat().st_nlink==1)
    data=TRANSPORT.read_bytes()
    require(digest(data)==PIN)
    m=dict(__file__=str(TRANSPORT),__name__="clean_base")
    exec(compile(data,str(TRANSPORT),"exec"),m)
    return m

def make_reader(base):
    class Operator(base):
        phase="init"
        actions=0
        completed=False
        running=None
        tx=None
        def start(self):
            self.request("initialize",dict(clientInfo=dict(name="km_copy_check",version="1.0"),capabilities={"experimentalApi":True}))
            self.send(dict(method="initialized"))
            params=dict(ephemeral=True,isolatedDynamicTools=True,dynamicTools=[SPEC],
                        baseInstructions="You are an independent test observer. Follow the current request. Never invent a tool call or its result.",
                        developerInstructions="No network, files, other tools or delegation. The first request is a no-tool self-check. Only use check_copy after a fresh explicit challenge in the next request.",cwd=str(self.folder),environments=[],selectedCapabilityRoots=[],sandbox="read-only")
            result=self.request("thread/start",params)
            info=result["thread"]
            require(result["modelProvider"]=="openai" and result["sandbox"]["type"]=="readOnly" and not result["sandbox"].get("networkAccess"))
            require(info["ephemeral"] is True and info["turns"]==[] and Path(info["cwd"])==self.folder)
            require(not any(info.get(k) for k in ("forkedFromId","parentThreadId","path")))
            require(uuid_ok(info["id"]))
            self.tid=info["id"]
            self.phase="probe"

        def request(self,method,params):
            result=super().request(method,params)
            if method=="turn/start":
                self.tx=result["turn"]["id"]
                require(uuid_ok(self.tx))
            return result

        def serve(self,msg):
            p=msg["params"]
            require(self.phase=="operation" and self.actions==0 and msg["method"]=="item/tool/call","unrequested")
            require(p["threadId"]==self.tid and p["turnId"]==self.tx and self.tx!=self.probe)
            require(p["tool"]==NAME and not p.get("namespace") and p["arguments"]==dict(challenge=self.challenge),"invalid_tool")
            require(self.running and self.running==p["callId"],"wrong_call")
            self.actions+=1
            result=self.action(self.tid,self.tx)
            self.body=report(result)
            text=encode(self.body).decode()
            self.send(dict(id=msg["id"],result=dict(success=True,contentItems=[dict(type="inputText",text=text)])))

        def receive(self,until):
            while time.monotonic()<until:
                msg=self.messages.get(timeout=max(0.05,until-time.monotonic()))
                require(isinstance(msg,dict),"closed")
                method=msg.get("method")
                p=msg.get("params",{})
                if "error" in msg:
                    err=msg["error"]
                    code=err.get("code")
                    reason=err.get("message","")
                    if self.phase=="init" and type(code) is int:
                        raise ValueError("init_"+str(code)+"_"+re.sub(r'[^a-zA-Z0-9_ ]','',reason)[:110])
                    raise ValueError("rpc_failed")
                if method=="error":
                    raise ValueError("native_turn_error")
                if method and "id" in msg:
                    self.serve(msg)
                    continue
                if method in ("item/started","item/completed"):
                    item=p["item"]
                    require(p["threadId"]==self.tid and p["turnId"]==self.tx)
                    kind=item["type"]
                    if kind=="dynamicToolCall":
                        require(self.phase=="operation" and item.get("tool")==NAME and not item.get("namespace"))
                        if method=="item/started":
                            require(self.running is None)
                            self.running=item["id"]
                        else:
                            require(not self.completed and self.actions==1 and item["id"]==self.running and item["success"] is True)
                            self.completed=True
                    else:require(kind in ("userMessage","agentMessage","reasoning"),"unexpected_item")
                return msg
            raise TimeoutError
    return Operator

def report(result):
    # Only fixed fields, never raw output, exception messages or material.
    data={k:result[k] for k in ("ok","restored","functional","adjacent","closed")}
    require(all(type(v) is bool for v in data.values()))
    require(result["authority"] is False)
    rows=result["phases"]
    require(isinstance(rows,list) and len(rows)<=16)
    # Give the independent operator phase-level anonymous equality evidence.
    sequence=[]
    for i,row in enumerate(rows):
        v=row.get("version")
        require(v in ("base","parent","joint"))
        a,b=row.get("sha256"),row.get("observed")
        require(all(re.fullmatch("[a-f0-9]{64}",s or "") for s in (a,b)))
        sequence.append([v,a[:16],b[:16]])
    data.update(count=len(rows),trace=digest(encode(rows)),sequence=sequence)
    return data

def operate(folder,action,record,guard,exclude=(),*,executable,expected):
    r=bridge()
    guard()
    seat=make_reader(r["Reader"])(folder,executable=executable,expected=expected)
    result={}
    try:
        seat.start()
        require(seat.tid not in exclude and seat.proc.poll() is None)
        audit,flags=seat.turn(r["PROBE"],75)
        require(uuid_ok(audit) and seat.tx==audit and audit!=seat.tid)
        require(re.fullmatch("[YUN]{6}",flags),"uncertain")
        record("probe",dict(session=seat.tid,preflight=audit,flags=flags,pid=seat.proc.pid,
                            isolated=True,ephemeral=True,tool_count=1,reader_sha256=PIN,cli_sha256=expected))
        require(flags=="NNNNNN" and seat.actions==0 and seat.proc.poll() is None,"unclean")
        guard()
        seat.challenge=os.urandom(16).hex()
        seat.probe=audit
        seat.tx=None
        seat.phase="operation"
        def execute(tid,tx):
            guard()
            require(tid==seat.tid and seat.proc.poll() is None)
            record("started",dict(session=tid,operation=tx,call_sha256=digest(seat.running.encode())))
            data=action(tid,tx)
            result.update(data)
            record("observed",dict(trace=digest(encode(data)),observations=data))
            return data
        seat.action=execute
        prompt=("Independent operational verification of a disposable copy. Invoke check_copy exactly once using challenge "+seat.challenge+
                ". Inspect the returned observations. Reply with a JSON object only with exactly two keys: trace (the trace string) and verdict. "
                "Check [version,copy hash,behavior hash] observations independently. Expect base twice, parent twice, joint twice, parent, base, joint twice. Reopened and restored pairs must agree by version. Changed copies need distinct behavior digests. Use observed only when all five checks are true and this exact sequence holds, otherwise hold. No other action.")
        token,reply=seat.turn(prompt,210)
        require(token==seat.tx and token!=audit and seat.actions==1 and seat.completed and seat.proc.poll() is None,"missing_action")
        body=seat.body
        answer=json.loads(reply)
        require(set(answer)=={"trace","verdict"} and answer["trace"]==body["trace"] and answer["verdict"] in ("hold","observed"),"reply")
        guard()
        result=dict(session=seat.tid,preflight=audit,operation=token,flags=flags,count=body["count"],
                    trace=body["trace"],verdict=answer["verdict"],reply_sha256=digest(reply.encode()),authority=False,
                    observed=answer["verdict"]=="observed" and body["count"]==10 and all(body[k] for k in
                    ("ok","restored","functional","closed","adjacent")))
    finally:
        seat.close()
        require(seat.proc.poll() is not None,"exit_unconfirmed")
    result["exited"]=True
    record("returned",result)
    return result
