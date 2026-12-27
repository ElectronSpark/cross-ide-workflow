"""On-demand connection diagnostics. No heartbeats, timers, or ownership leases."""
import os
import re
import sys
import weakref

from .schema import require


# Local named events disappear when the last handle closes, including after a
# crash. An observation is only about this adapter, never the editor or device.
_session = None
OFFER_WINDOW = "julianday(announced) BETWEEN julianday(?, '-30 minutes') AND julianday(?)"
if sys.platform == 'win32':
    import ctypes as ct
    import ctypes.wintypes as wt

    _kernel = ct.WinDLL('kernel32', use_last_error=True)
    _kernel.CreateEventW.argtypes = (ct.c_void_p, wt.BOOL, wt.BOOL, wt.LPCWSTR)
    _kernel.CreateEventW.restype = wt.HANDLE
    _kernel.OpenEventW.argtypes = (wt.DWORD, wt.BOOL, wt.LPCWSTR)
    _kernel.OpenEventW.restype = wt.HANDLE
    _kernel.CloseHandle.argtypes = (wt.HANDLE,)
    _kernel.CloseHandle.restype = wt.BOOL
    _kernel.ProcessIdToSessionId.argtypes = (wt.DWORD, ct.POINTER(wt.DWORD))
    _kernel.ProcessIdToSessionId.restype = wt.BOOL
    _number = wt.DWORD()
    if _kernel.ProcessIdToSessionId(os.getpid(), ct.byref(_number)):
        _session = _number.value


def _name(project, run):
    return 'Local\\WorkspaceFlow.' + project + '.' + run


class Marker:
    """One non-inherited handle per stdio run. No persistent side files."""
    def __init__(self, project, run):
        self.binding = None
        if _session is None:
            return
        ct.set_last_error(0)
        h = _kernel.CreateEventW(None, True, False, _name(project, run))
        if h:
            if ct.get_last_error() == 183:  # ERROR_ALREADY_EXISTS
                _kernel.CloseHandle(h)
                return
            weakref.finalize(self, _kernel.CloseHandle, h)
            self.binding = dict(run=run, session=_session)


def tracking_supported():
    return _session is not None


def observe(project, run):
    if _session is None or not re.fullmatch('r-[0-9a-f]{24}', run or ''):
        return 'unknown'
    h = _kernel.OpenEventW(0x00100000, False, _name(project, run))  # SYNCHRONIZE
    if not h:
        return 'missing' if ct.get_last_error() == 2 else 'unknown'
    _kernel.CloseHandle(h)
    return 'present'


def binding_state(project, t):
    run = t.get('owner') or t.get('target_run')
    if not run:
        return 'none'
    # Untracked 1.0 tasks and other Windows sessions cannot be diagnosed.
    if _session is None or t.get('binding') != dict(run=run, session=_session):
        return 'unknown'
    return observe(project, run)


def check_lost_offer(project, task, slots, previous, replacement):
    """Same preconditions for preparing a candidate and the operator's redirect."""
    require(task['state']=='offered' and not task['owner'] and not slots,
            'STATE','Only an unaccepted offer with no owner or resources can be redirected')
    require(previous and previous==task.get('target_run') and previous!=replacement,
            'WRONG_TARGET','Confirm the previous and replacement target run IDs')
    require(binding_state(project,task)=='missing','TARGET_UNVERIFIED',
            'Original marker is live or unverified. Check with the original recipient')


def prepare_candidate(db, project, task, slots, previous, run, client, model, timestamp):
    """Work connection only. This is an availability update, never a task transition."""
    check_lost_offer(project, task, slots, previous, run)
    require(observe(project, run)=='present', 'TARGET_OFFLINE', 'Cannot verify replacement marker')
    busy = db.execute("""SELECT 1 FROM tasks WHERE json_extract(body,'$.owner')=?
                         OR json_extract(body,'$.target_run')=? LIMIT 1""", (run,run)).fetchone()
    require(not busy and not db.execute('SELECT 1 FROM resources WHERE owner=?',(run,)).fetchone(),
            'BUSY','Use an idle work connection for recovery')
    # Preserve a current announcement on a repeated probe. Never extend its window silently.
    existing = db.execute('SELECT announced FROM offers WHERE run=? AND '+OFFER_WINDOW,
                          (run,timestamp,timestamp)).fetchone()
    if not existing:
        db.execute('DELETE FROM offers WHERE run=?', (run,))
        db.execute('INSERT INTO offers VALUES(?,?,?,?)', (run,client,model,timestamp))
    return dict(task_id=task['task_id'], version=task['version'], generation=task['generation'],
                state='offered', target_run=previous, presence='missing', owner=None, held=[],
                self_presence='present', availability_scope='general', announced=existing[0] if existing else timestamp,
                next_step='await_redirect')


def recipient(db, project, run, timestamp, *, redirect=False):
    """Recheck consent and presence in the same transaction as the offer."""
    require(bool(re.fullmatch('r-[0-9a-f]{24}', run or '')),
            'WRONG_TARGET', 'Use the exact recipient run_id')
    offer = db.execute("SELECT 1 FROM offers WHERE run=? AND " + OFFER_WINDOW,
                       (run, timestamp, timestamp)).fetchone()
    require(offer, 'TARGET_UNAVAILABLE', 'Request a fresh availability registration from the recipient')
    # A redirect always needs positive evidence. Older non-Windows clients
    # can still do an ordinary bilateral handoff with explicit registration.
    if _session is None and not redirect:
        return None
    require(observe(project, run) == 'present', 'TARGET_OFFLINE',
            'Target marker unavailable. Verify its new run before handing off')
    return dict(run=run, session=_session)


def diagnostics(db, project, task):
    role = 'owner' if task.get('owner') else 'target' if task.get('target_run') else None
    presence = binding_state(project, task)
    phase = task['state']
    step = 'none'
    if phase == 'active':
        step = 'stay_active' if presence == 'present' else 'verify_owner'
    elif phase == 'offered':
        step = 'wait_accept' if presence == 'present' else 'verify_target'
    elif phase == 'stopping':
        held = db.execute('SELECT 1 FROM resources WHERE task_id=? LIMIT 1',
                          (task['task_id'],)).fetchone()
        step = 'release_resources' if held else 'confirm_stop'
    elif phase in ('paused', 'blocked'):
        step = 'manual_resume'
    event = db.execute('SELECT seq,action,at FROM events WHERE task_id=? ORDER BY seq DESC LIMIT 1',
                       (task['task_id'],)).fetchone()
    return dict(role=role, presence=presence, next_step=step,
                last_event=dict(event) if event else None)
