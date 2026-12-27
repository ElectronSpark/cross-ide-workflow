"""One independent review on one fresh, verified workflow_hub connection.

Only a non-contributor with a clean context may confirm context_clean. A fresh
process cannot verify this human check. Verify the candidate independently and
create your own evidence under evidence/<task_id>/ before calling decide.
Leaving the context without deciding makes no review submission.
For advance assignment, one coordinator names a single independent reviewer
before work starts and tells the worker not to dispatch another reviewer.
"""
import argparse
from contextlib import contextmanager, suppress
from copy import deepcopy
from itertools import count
import json
from pathlib import Path
import re
import secrets
import subprocess
import sys
import threading
from time import monotonic, sleep

if __package__:
    from . import probe
    from .kmhub import VERSION, schema
else:
    if __name__ == '__main__':  # -I omits the script directory
        sys.path.insert(0, str(Path(__file__).resolve().parent))
    import probe
    from kmhub import VERSION, schema


_CALLS = ('km_session', 'km_review_packet', 'km_review')
_WAITABLE = ('NOT_FOUND', 'NOT_REVIEWABLE')


class ReviewError(RuntimeError):
    """A short local or service error code, without payloads or paths."""

    def __init__(self, code):
        super().__init__(code)
        self.code = code


def _require(condition, code='PROTOCOL'):
    if not condition:
        raise ReviewError(code)


def _validate(name, args):
    try:
        schema.validate(name, args)
    except schema.Rejected as exc:
        raise ReviewError(exc.code) from None


@contextmanager
def _exchange(process, *, submitting=False, deadline=None):
    # Bound both writes and reads on Windows. No timer runs during sleep or testing.
    timeout = probe.TIMEOUT
    timeout_code = 'OUTCOME_UNKNOWN' if submitting else 'TIMEOUT'
    if deadline is not None:
        remaining = deadline - monotonic()
        _require(remaining > 0, 'WAIT_TIMEOUT')
        if remaining <= timeout:
            timeout, timeout_code = remaining, 'WAIT_TIMEOUT'
    expired = threading.Event()

    def terminate():
        expired.set()
        with suppress(OSError):
            process.kill()

    timer = threading.Timer(timeout, terminate)
    timer.start()
    try:
        yield
    except KeyboardInterrupt:
        if submitting:
            raise ReviewError('OUTCOME_UNKNOWN') from None
        raise
    except (OSError, ValueError, TypeError, KeyError, RecursionError):
        raise ReviewError('OUTCOME_UNKNOWN' if submitting else 'PROTOCOL') from None
    finally:
        timer.cancel()
        timer.join()
        if expired.is_set():
            raise ReviewError(timeout_code) from None


def _initialize(process):
    hello = probe.rpc(process, 'initialize', dict(protocolVersion=probe.PROTOCOL,
        capabilities={}, clientInfo=dict(name='km-review', version=VERSION)), 1)
    _require(hello.get('protocolVersion') == probe.PROTOCOL
             and hello.get('serverInfo') == dict(name='workflow_hub', version=VERSION)
             and isinstance(hello.get('capabilities'), dict)
             and 'tools' in hello['capabilities'], 'WRONG_SERVICE')
    probe.rpc(process, 'notifications/initialized', {})
    listing = probe.rpc(process, 'tools/list', {}, 2)
    tools = listing.get('tools')
    _require(type(tools) is list and not listing.get('nextCursor'), 'SCHEMA')
    for name in _CALLS:
        matches = [item.get('inputSchema') for item in tools
                   if isinstance(item, dict) and item.get('name') == name]
        # Compare JSON types too. In Python, true and the integer 1 compare equal.
        expected = schema.TOOLS[name]['inputSchema']
        _require(len(matches) == 1 and json.dumps(matches[0], sort_keys=True)
                 == json.dumps(expected, sort_keys=True), 'SCHEMA')


def _call(process, name, args, rpc_id):
    _require(name in _CALLS, 'REVIEW_ONLY')
    _validate(name, args)
    invalid = 'OUTCOME_UNKNOWN' if name == 'km_review' else 'PROTOCOL'
    result = probe.rpc(process, 'tools/call', dict(name=name, arguments=args), rpc_id)
    content = result.get('content')
    _require(type(content) is list and len(content) == 1 and type(content[0]) is dict
             and content[0].get('type') == 'text' and type(content[0].get('text')) is str, invalid)
    data = json.loads(content[0]['text'], object_pairs_hook=probe.unique_object)
    _require(type(data) is dict, invalid)
    if data.get('ok') is False and result.get('isError') is True:
        code = data.get('code')
        _require(type(code) is str and re.fullmatch('[A-Z][A-Z0-9_]{0,47}', code), invalid)
        _require(data.keys() <= {'ok', 'code', 'message'} and type(data.get('message', '')) is str,
                 invalid)
        raise ReviewError(code)
    _require(data.get('ok') is True and result.get('isError') is False, invalid)
    return data


def _check_packet(data, task):
    flags = data.get('preflight')
    _require(type(flags) is dict and set(flags) == {'state_write', 'evidence_write'}
             and all(flag is True for flag in flags.values()), 'PREFLIGHT')
    _require(set(data) == {'ok', 'task_id', 'version', 'baseline', 'criteria',
                           'preflight', 'candidate', 'proof'}
             and data['task_id'] == task and type(data['version']) is int
             and 1 <= data['version'] <= schema.VERSION['maximum']
             and all(type(data[k]) is str and data[k].strip()
                     for k in ('baseline', 'criteria', 'candidate')), 'PACKET')
    proof = data['proof']
    _require(type(proof) is dict and set(proof) == {'ref', 'bytes', 'sha256'}
             and type(proof['bytes']) is int and 0 < proof['bytes'] <= 8 * 1024 * 1024
             and type(proof['sha256']) is str and re.fullmatch('[0-9a-f]{64}', proof['sha256'])
             and type(proof['ref']) is str and '..' not in proof['ref']
             and all(re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]{0,95}', part)
                     for part in proof['ref'].split('/')), 'PACKET')


class ReviewClient:
    """Single-use context. wait_seconds bounds the wait for the first packet only."""

    def __init__(self, task_id, project_id, client='codex', *, context_clean=False, wait_seconds=0):
        _require(context_clean is True, 'CONTEXT_CHECK')
        _require(type(wait_seconds) is int and 0 <= wait_seconds <= 1200, 'WAIT_SECONDS')
        _require(type(client) is str and client in probe.CONFIGS, 'CLIENT')
        _require(type(project_id) is str and re.fullmatch('km-[0-9a-f]{24}', project_id),
                 'WRONG_PROJECT')
        _validate('km_review_packet', dict(task_id=task_id))
        self._task, self._project, self._client = task_id, project_id, client
        self._wait_seconds = wait_seconds
        self._rpc_ids = count(3)  # initialize and tools/list use 1 and 2
        self._used = False
        self._process = self._packet = self.run_id = None
        self._decision = threading.Lock()

    def __enter__(self):
        _require(not self._used, 'FRESH_REQUIRED')
        self._used = True
        try:
            command = probe.verified_command(self._client)
        except (OSError, ValueError, TypeError, RecursionError):
            raise ReviewError('CONFIGURATION') from None
        try:
            self._process = subprocess.Popen(command, cwd=probe.ROOT, stdin=subprocess.PIPE,
                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        except OSError:
            raise ReviewError('LAUNCH') from None
        try:
            with _exchange(self._process):
                _initialize(self._process)
                session = _call(self._process, 'km_session', dict(mode='review', context_clean=True),
                                next(self._rpc_ids))
                _require(session.get('project_id') == self._project, 'WRONG_PROJECT')
                _require(session.get('client') == self._client and session.get('mode') == 'review'
                         and session.get('service_version') == VERSION
                         and session.get('context_check') == 'self_declared_clean'
                         and session.get('preflight') == 'required_on_packet'
                         and type(session.get('run_id')) is str
                         and re.fullmatch('r-[0-9a-f]{24}', session['run_id']), 'SESSION')
            self._packet, self.run_id = self._first_packet(), session['run_id']
            return self
        except BaseException:
            self._close()
            raise

    def _first_packet(self):
        deadline = monotonic() + self._wait_seconds if self._wait_seconds else None
        delay = 0.5
        while True:
            try:
                with _exchange(self._process, deadline=deadline):
                    packet = _call(self._process, 'km_review_packet', dict(task_id=self._task),
                                   next(self._rpc_ids))
                    _check_packet(packet, self._task)
                    return packet
            except ReviewError as exc:
                if deadline is None or exc.code not in _WAITABLE:
                    raise
            remaining = deadline - monotonic()
            _require(remaining > 0, 'WAIT_TIMEOUT')
            sleep(min(delay, remaining))
            delay = min(delay * 2, 5)

    @property
    def packet(self):
        _require(self._packet is not None, 'NEED_PACKET')
        return deepcopy(self._packet)

    def decide(self, verdict, evidence, note):
        """Once only. Supply pass or revise, your relative evidence path and a short note."""
        _require(self._packet is not None, 'NEED_PACKET')
        _require(self._decision.acquire(blocking=False), 'ALREADY_ATTEMPTED')
        args = dict(task_id=self._task, version=self._packet['version'],
                    request_id='review-' + secrets.token_hex(16), independent=True,
                    verdict=verdict, evidence=evidence, note=note)
        _validate('km_review', args)
        _require(evidence.casefold() != self._packet['proof']['ref'].casefold(), 'INDEPENDENCE')
        with _exchange(self._process, submitting=True):
            result = _call(self._process, 'km_review', args, next(self._rpc_ids))
            _require(set(result) == {'ok', 'task_id', 'version', 'state', 'generation'}
                     and result['task_id'] == self._task and type(result['version']) is int
                     and result['version'] == args['version'] + 1
                     and result['state'] == ('done' if verdict == 'pass' else 'open')
                     and type(result['generation']) is int, 'OUTCOME_UNKNOWN')
            return result

    def _close(self):
        process, self._process, self._packet = self._process, None, None
        if process is None:
            return
        with process:
            with suppress(OSError):
                process.stdin.close()
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.kill()

    def __exit__(self, *exc):
        self._close()


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('task_id')
    parser.add_argument('--project-id', required=True)
    parser.add_argument('--client', choices=probe.CONFIGS, default='codex')
    parser.add_argument('--wait-seconds', type=int, default=0,
                        help='Wait up to 0–1200 seconds for the first packet. Default is one attempt.')
    parser.add_argument('--context-clean', action='store_true',
                        help='I am independent and have no author notes, history or prior conclusions.')
    args = parser.parse_args()
    try:
        with ReviewClient(args.task_id, args.project_id, args.client,
                          context_clean=args.context_clean, wait_seconds=args.wait_seconds) as review:
            print(json.dumps(dict(run_id=review.run_id, packet=review.packet),
                             ensure_ascii=False), flush=True)
            print('请先另开终端独立实测并自备证据。任一项留空取消。', file=sys.stderr)
            answers = []
            for prompt in ('裁定 (pass/revise)', '任务证据目录下的相对文件名', '简短结论'):
                print(prompt, file=sys.stderr, flush=True)
                line = sys.stdin.readline().rstrip('\r\n')
                if not line.strip():
                    return 0
                if not answers:
                    _require(line in ('pass', 'revise'), 'ARGUMENTS')
                answers.append(line)
            print(json.dumps(review.decide(*answers), ensure_ascii=False), flush=True)
            return 0
    except ReviewError as exc:
        print(exc.code, file=sys.stderr)
        return 2
    except (KeyboardInterrupt, OSError):
        print('INTERRUPTED', file=sys.stderr)
        return 3


if __name__ == '__main__':
    raise SystemExit(main())
