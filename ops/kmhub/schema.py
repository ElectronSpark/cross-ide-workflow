"""One definition for wire schemas, input validation and CLI reference."""
import re


class Rejected(Exception):
    def __init__(self, code, message):
        self.code = code
        super().__init__(message)


def require(condition, code, message):
    if not condition:
        raise Rejected(code, message)


def string(maxlen, description, **extra):
    return dict(type="string", minLength=1, maxLength=maxlen, description=description, **extra)


def option(desc, *values):
    return string(32, desc, enum=list(values))


def number(desc, low=0, high=2147483647):
    return dict(type="integer", description=desc, minimum=low, maximum=high)


def token(desc):
    return string(72, desc, pattern=r"^[A-Za-z0-9][A-Za-z0-9._-]{0,71}$")


TID = token("Stable task ID. Never create another ID to retry a blocked task.")
VERSION = number("Latest version from get/list/packet. Refresh on conflict.", 1)
RID = token("Unique action ID. Reuse exactly for retries on this connection only.")
NOTE = string(500, "Short non-sensitive summary, no actual project data or secrets.")
REF = string(150, "Relative proof file under evidence/<task_id>/. No absolute paths or links.")
CONFIRM = dict(type='boolean', const=True, description='Must be true after actual verification.')
BASE = dict(task_id=TID, version=VERSION, request_id=RID)
RECONNECT = dict(
    project_id=string(27, 'Reconnect only. Exact project ID.', pattern=r'^km-[0-9a-f]{24}$'),
    task_id=TID, version=VERSION,
    previous_run=string(26, 'Complete offline offer target ID.', pattern=r'^r-[0-9a-f]{24}$'))
TOOLS = {}


def define(name, purpose, required=None, optional=None, write=False):
    props = {**(required or {}), **(optional or {})}
    TOOLS['km_'+name] = dict(name='km_'+name, description=purpose,
        inputSchema=dict(type="object", properties=props, required=list(required or {}),
                         additionalProperties=False),
        annotations=dict(readOnlyHint=not write, destructiveHint=False, openWorldHint=False))


define('status', 'Identify this local connection, project, task counts and constraints. No claim.')
define('session','For independent review, first call with mode=review and context_clean=true after isolation checks. Work prevents review. To re-register for a lost offer, supply availability=available plus project_id, task_id, version and previous_run together. No redirect or accept.',
       optional=dict(mode=option('Connection role','work','review'),
                     context_clean=dict(type='boolean',description='Review only. Confirm no author notes, history or prior conclusions in context. False disqualifies this run.'),
                     model=string(96,'Display label only. Do not invent the model.'),
                     availability=option('Register for a handoff for 30 minutes, or withdraw.', 'available','withdraw'),
                     **RECONNECT),write=True)
define('list','List shared work items. Pagination uses after_id, not an offset.',
       optional=dict(after_id=TID, limit=number('Rows',1,100), state=option('Optional state','open','active','offered','stopping','paused','blocked','review','done')))
define('get','Read state, holder, proofs, resources and recovery hints. Missing markers never grant rights.',dict(task_id=TID))
define('events','Read ordered audit receipts after a sequence. No automatic dispatch.',
       optional=dict(after=number('Last sequence already read'),task_id=TID,limit=number('Rows',1,100)))
define('create','Register authorized non-sensitive work metadata. No files are created by this operation.',
       dict(task_id=TID,request_id=RID,title=string(120,'Short task goal'),scope=string(120,'Logical exclusive scope, e.g. app/ui or build. Slash separated.'),
            baseline=string(160,'Pinned input version or snapshot ID'),criteria=string(640,'Objective acceptance criteria')),write=True)
define('claim','Exclusively claim an open scope and assign this run a new generation.',BASE,write=True)
define('handoff','After stopping and releasing resources, offer work to one verified available run. The target must accept.',
       dict(**BASE,target_run=token('Receiving run_id from km_status'),note=NOTE,stopped=CONFIRM),write=True)
define('accept','Accept a specific offer on its intended connection.',BASE,write=True)
define('pause','Request a stop. An active owner must explicitly acknowledge. Does not kill any process.',
       dict(**BASE,reason=NOTE),write=True)
define('ack_stop','Owner confirms actual stop and release after a pause request.',
       dict(**BASE,stopped=CONFIRM),write=True)
define('block','Record a blocker once after stopping. Reopening requires local operator action.',
       dict(**BASE,reason=NOTE,stopped=CONFIRM),write=True)
define('resource','Reserve a coordination slot or release with the same ticket. This never grants device or execution permission.',
       dict(**BASE,action=option('Requested change','acquire','release'),resource=option('Shared resource','device','build','integration')),
       dict(ticket=token('Exact resource ticket required for release')),write=True)
define('submit','Stop work and pin evidence for independent review. Only accepts existing non-sensitive evidence under this task.',
       dict(**BASE,candidate=string(160,'Immutable candidate commit or equivalent ID'),evidence=REF,stopped=CONFIRM),
       dict(note=NOTE),write=True)
define('review_packet','Review only. Check write access with a rolled-back receipt and temporary evidence file before returning one minimal packet. No task mutation.',dict(task_id=TID),write=True)
define('review','Review that exact packet from a separate clean context. Requires independent evidence. Rejection reopens the task.',
       dict(**BASE,verdict=option('Independent outcome','pass','revise'),evidence=REF,independent=CONFIRM,note=NOTE),write=True)


def validate(name, args):
    require(isinstance(name,str) and name in TOOLS,'UNKNOWN_TOOL','Unknown tool')
    require(type(args) is dict,'ARGUMENTS','Expected an object')
    schema=TOOLS[name]['inputSchema']
    require(set(schema['required']) <= args.keys() <= schema['properties'].keys(),
            'ARGUMENTS','Check required and unexpected arguments in tools/list')
    if name=='km_session' and RECONNECT.keys() & args.keys():
        require(RECONNECT.keys() <= args.keys() and args.get('availability')=='available',
                'ARGUMENTS','Reconnect needs availability=available, project_id, task_id, version and previous_run')
        require('model' not in args,'ARGUMENTS','Change model labels separately from recovery')
    for key,value in args.items():
        d=schema['properties'][key]
        if d['type']=='string':
            good=(type(value) is str and value==value.strip() and 1<=len(value)<=d['maxLength']
                  and not any(ord(c)<32 or 0xd800<=ord(c)<=0xdfff for c in value)
                  and ('enum' not in d or value in d['enum'])
                  and ('pattern' not in d or re.fullmatch(d['pattern'],value)))
        elif d['type']=='integer':
            good=type(value) is int and d['minimum']<=value<=d['maximum']
        else:
            good=type(value) is bool and ('const' not in d or value is d['const'])
        require(good,'ARGUMENTS','Invalid '+key)
    if 'task_id' in args:
        task=args['task_id']
        require('..' not in task and not task.endswith('.') and
                not re.fullmatch(r'(?i:CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9])',task.split('.')[0]),
                'ARGUMENTS','Task ID must be usable as a Windows evidence directory name')
