"""Local tools-only MCP endpoint. stdio is exclusively newline-framed JSON-RPC."""
import hashlib
import json
from pathlib import Path
import sqlite3
import sys
from . import VERSION
from .schema import TOOLS, Rejected
from .engine import Run
from .storage import Store, encode

LEGACY = ('2025-11-25','2025-06-18','2025-03-26','2024-11-05')
MODERN = '2026-07-28'
INFO = {'name':'workflow_hub','version':VERSION}
CAPS = {'tools':{'listChanged':False}}
GUIDE = ('For current continuous-v1 work metadata, call km_lane_view. '
         'km_status, km_list, km_get and km_events refer only to the separate collaboration queue. '
         'If a queue is unavailable, never substitute the other queue. '
         'For an authorized offline target replacement only, km_session with availability=available, project_id, '
         'task_id, version and previous_run verifies the original offer and registers general availability. '
         'Wait for operator redirect and read the new offer before accepting. '
         'Reviewers must first check isolation, then call km_session(mode=review, context_clean=true) '
         'before any work calls. Wait for km_review_packet preflight before testing. '
         'Never include restricted material, passwords or personal data. Use the current version and a unique request_id.')
VIEW_PIN = '885f128e90c679dac0aa765bcad362a3cec945eac4385265f64795b45f0b355e'
COLLABORATION = ('km_status','km_list','km_get','km_events')


def live_module(root):
    # The original adapters put their own ops directory first on sys.path.
    # Only an explicitly installed, matching module can extend the catalog.
    path = root / 'ops' / 'lane_view.py'
    try:
        if (root != Path(__file__).resolve().parents[2] or not path.is_file()
                or path.resolve(strict=True) != path or path.stat().st_nlink != 1
                or path.stat().st_size > 65536
                or hashlib.sha256(path.read_bytes()).hexdigest() != VIEW_PIN):
            return None
        import lane_view
        if Path(lane_view.__file__).resolve(strict=True) == path:
            return lane_view
    except (ImportError, OSError, ValueError, RuntimeError, SyntaxError):
        pass
    return None


def unique(items):
    d=dict(items)
    if len(d)!=len(items):
        raise ValueError('duplicate keys')
    return d


def failure(code, text, ident=None, extra=None):
    error=dict(code=code,message=text)
    if extra is not None:
        error['data']=extra
    return dict(jsonrpc='2.0',id=ident,error=error)


class Endpoint:
    def __init__(self,run):
        self.run=run
        self.initialized=False
        self.live=live_module(run.store.root)

    def call(self,name,args):
        if name == 'km_lane_view':
            if self.run.mode != 'work' or self.run.disqualified:
                raise Rejected('REVIEW_ONLY','No work history on review connections.')
            if not self.live:
                raise Rejected('VIEW_UNAVAILABLE','No live metadata available. No history fallback.')
            self.run.exposed=True
            root=self.run.store.root/'runtime'/'continuous-v1'
            return dict(self.live.query(root,args),client=self.run.client)
        return self.run.call(name,args)

    def handle(self,req):
        if not isinstance(req,dict) or req.get('jsonrpc')!='2.0' or not isinstance(req.get('method'),str):
            return failure(-32600,'Invalid request')
        if 'id' not in req:
            return None
        i=req['id']
        if type(i) not in (str,int):
            return failure(-32600,'Invalid request ID')
        method=req['method']
        params=req.get('params',{})
        if not isinstance(params,dict):
            return failure(-32602,'Invalid parameters',i)
        meta=params.get('_meta',req.get('_meta',{}))
        if type(meta) is not dict:
            return failure(-32602,'Invalid metadata',i)
        ver=meta.get('io.modelcontextprotocol/protocolVersion')
        modern=ver is not None or method=='server/discover'
        if modern and ver not in (None,MODERN):
            return failure(-32022,'Unsupported protocol version',i,dict(supported=[MODERN,*LEGACY],requested=ver))
        if method=='server/discover':
            result=dict(supportedVersions=[MODERN,*LEGACY],capabilities=CAPS,instructions=GUIDE)
        elif method=='initialize' and not modern:
            if self.initialized:
                return failure(-32600,'Already initialized',i)
            requested=params.get('protocolVersion')
            self.initialized=True
            result=dict(serverInfo=INFO,protocolVersion=requested if requested in LEGACY else LEGACY[0],
                        capabilities=CAPS,instructions=GUIDE)
        elif method=='ping':
            result={}
        elif not modern and not self.initialized:
            return failure(-32002,'Initialize first',i)
        elif method=='tools/list':
            tools=[dict(t,description='Collaboration queue only. '+t['description'])
                   if t['name'] in COLLABORATION else t for t in TOOLS.values()]
            if self.live:
                tools.append(self.live.TOOL)
            result={'tools':tools}
        elif method=='tools/call':
            name=params.get('name')
            try:
                reply=self.call(name,params.get('arguments',{}))
            except Rejected as exc:
                reply=dict(ok=False,code=exc.code,message=str(exc))
            except (sqlite3.Error, OSError, ValueError):
                reply=dict(ok=False,code='STATE_UNAVAILABLE',message='Check project state, schema or busy database. No fallback database.')
            if name in COLLABORATION:
                reply=dict(reply,source='workflow_hub',historical=False,
                           current_view='km_lane_view' if self.live else None)
            result={'content':[{'type':'text','text':encode(reply)}],'isError':not reply['ok']}
        else:
            return failure(-32601,'Method not found',i)
        if modern:
            result.update(resultType='complete',_meta={'io.modelcontextprotocol/serverInfo':INFO})
            if method in ('server/discover','tools/list'):
                # Required by 2026-07-28 CacheableResult. Never reuse project
                # discovery metadata across clients or cache task responses.
                result.update(ttlMs=0,cacheScope='private')
        return dict(jsonrpc='2.0',id=i,result=result)


def serve(client):
    endpoint=Endpoint(Run(Store(Path(__file__).resolve().parents[2]),client))
    limit=1024*1024
    while True:
        raw=sys.stdin.buffer.readline(limit+1)
        if not raw:
            return 0
        if len(raw)>limit:
            while raw and not raw.endswith(b'\n'):
                raw=sys.stdin.buffer.readline(limit+1)
            reply=failure(-32600,'Request too large')
        elif not raw.strip():
            continue
        else:
            try:
                request=json.loads(raw.decode('utf8'),object_pairs_hook=unique,
                                   parse_constant=lambda _: (_ for _ in ()).throw(ValueError()))
                reply=endpoint.handle(request)
            except (ValueError,RecursionError):
                reply=failure(-32700,'Parse error')
            except Exception:
                reply=failure(-32603,'Internal error')
        if reply is not None:
            try:
                sys.stdout.buffer.write((encode(reply)+'\n').encode('utf8',errors='backslashreplace'))
                sys.stdout.buffer.flush()
            except BrokenPipeError:
                return 0
