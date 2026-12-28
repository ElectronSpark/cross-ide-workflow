"""Run the S7.13h backend checks, optionally with the continuity suite."""
import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
import tempfile
import time


MARKER = b'WORKFLOW_S7_SYNTHETIC_EXECUTOR_ONLY_V1'
SCRIPTS = ('s712_escalation.py', 'batch_resume_pilot.py', 'test_batch_git_resume.py', 'smoke.py', 'remote_events.py')
DEFAULT_DEPENDENCIES = ('batch_git.py', 's4_web.py', 's4b_web.py', 's76.py', 's79_browser.py', 's7_native.py')
CONTINUITY_SCRIPTS = ('s714_handoff.py', 's714_settle.py', 's715_roles.py', 's715_delegate.py',
                      's715_boundary.py', 's715_discover.py', 's77.py')
CONTINUITY_DEPENDENCIES = (
    'batch_git.py', 'rollout_drill.py', 's4_web.py', 's4b_web.py',
    's714_snapshot.py', 's76.py', 's77_admit.py', 's77_fair.py', 's77_recovery.py',
    's77_repair.py', 's77_wake.py', 's79_browser.py', 's79_roles.py', 's7_native.py',
    'verify_snapshot.py',
)
RECOVERY_SCRIPTS = ('s714_receipt_actions.py', 's715_scope.py', 's716_inbox.py',
                    'test_pr_receipt.py', 'test_pr_process.py', 's716_receipt.py',
                    'test_pr_audit.py', 's716_audit.py', 'test_pr_sweep.py',
                    'test_pr_pages.py', 's716_pages.py')
AUDIT_DEPENDENCIES = ('pr_audit.py', 'pr_receipt.py', 'test_revision_inspection.py',
                      'test_repair_binding.py', 'batch_git.py', 's4_web.py',
                      'rollout_drill.py', 's4b_web.py', 's77_admit.py', 's77_fair.py',
                      's77_recovery.py', 's77_repair.py', 's77_wake.py', 's79_roles.py',
                      's7_native.py', 'verify_snapshot.py')
RECOVERY_DEPENDENCIES = (*AUDIT_DEPENDENCIES, 's79_trust.py')
REPAIR_SCRIPTS = ('test_repair_receipt.py', 's718_receipt.py', 's718_parallel.py',
                  's719_plan.py', 'test_repair_binding.py', 'test_revision_inspection.py',
                  'test_repair_handoff.py', 's719_handoff.py')
REPAIR_DEPENDENCIES = ('batch_revision_scan.py', 'repair_handoff.py', 'batch_git.py')
REPAIR_SUITE_DEPENDENCIES = ('repair_receipt.py', 's4_web.py', 'rollout_drill.py', 's714_handoff.py',
                             's715_delegate.py', 's715_discover.py', 's715_roles.py', 's715_boundary.py',
                             's77.py', 'smoke.py', 's4b_web.py', 'verify_snapshot.py', 's7_native.py',
                             's79_roles.py', 's77_admit.py', 's77_fair.py', 's77_recovery.py',
                             's77_repair.py', 's77_wake.py', 's79_browser.py')
REPLAY_SCRIPTS = ('s720_packet.py', 's720_replay.py', 's720_resume.py')
REPLAY_DEPENDENCIES = (
    *REPAIR_DEPENDENCIES, 'repair_replay.py', 'repair_replay_receipt.py', 's719_handoff.py',
    'test_revision_inspection.py', 's715_boundary.py', 's719_plan.py', 's714_handoff.py',
    's715_roles.py', 's77.py', 'smoke.py', 'test_repair_binding.py', 's4_web.py', 's4b_web.py',
    's79_roles.py', 's7_native.py', 'rollout_drill.py', 'verify_snapshot.py', 's79_browser.py',
    's77_admit.py', 's77_fair.py', 's77_recovery.py', 's77_repair.py', 's77_wake.py',
)
REPORT_SCRIPTS = ('s722_replay.py', 's722_dispute.py', 'test_replay_relay.py',
                  'test_reserved_replay.py', 'test_replay_start.py', 's722_relay.py')
REPORT_DEPENDENCIES = ('s712_escalation.py', 's76.py', 'repair_replay_relay.py',
                       'repair_replay_start.py', 'repair_replay_follow.py')
PREVIOUS_REPAIR_VERSION = '5.47.0'
PREVIOUS_REPLAY_VERSION = '5.49.0'
PREVIOUS_REPORT_VERSION = '5.50.0'
PREVIOUS_VERSION = '5.45.0'
PREVIOUS_PR_VERSION = '5.46.0'
SYSTEM_ENV = {'PATH', 'SYSTEMROOT', 'WINDIR', 'SYSTEMDRIVE', 'COMSPEC', 'PATHEXT',
              'PROGRAMFILES', 'PROGRAMFILES(X86)', 'PROGRAMDATA', 'USERPROFILE', 'LOCALAPPDATA', 'APPDATA'}


class InvalidInput(ValueError):
    """Safe, constant diagnostics suitable for public test output."""


def require(condition, message):
    if not condition:
        raise InvalidInput(message)


def isolated(path):
    full = path.absolute()
    parts = tuple(part.casefold() for part in full.parts)
    require('..' not in full.parts and ('workflow35', 'live') not in zip(parts, parts[1:]),
            'Use paths outside the formal runtime')
    for directory in reversed(full.parents):
        expect(directory, stat.S_ISDIR)
    return full


def expect(path, kind):
    info = path.lstat()
    require(kind(info.st_mode) and not getattr(info, 'st_file_attributes', 0)
            & stat.FILE_ATTRIBUTE_REPARSE_POINT, 'Use regular files and local directories without redirects')


def binary(path, *, synthetic):
    expect(path, stat.S_ISREG)
    with path.open('rb') as stream:
        signature = stream.read(4)
        require(signature.startswith(b'MZ') if path.suffix.lower() == '.exe' else signature == b'\x7fELF',
                'Expected a compiled local executable')
        stream.seek(0)
        digest = hashlib.sha256()
        previous = b''
        marker = False
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
            marker = marker or MARKER in previous + block
            previous = block[1-len(MARKER):]
    require(marker == synthetic, 'The executor alone must contain the S7 synthetic marker')
    return digest.hexdigest()


def digest_matches(programs, pinned, names):
    try:
        return all(binary(isolated(programs[name]), synthetic=name == 'fixture') == pinned[name] for name in names)
    except (InvalidInput, OSError):
        return False


def script_groups(continuity=False, recovery=False, repair=False, replay=False, replay_reports=False):
    scripts = (*SCRIPTS, *DEFAULT_DEPENDENCIES)
    if repair:
        scripts = (*SCRIPTS[1:3], *REPAIR_SCRIPTS, *REPAIR_DEPENDENCIES, *REPAIR_SUITE_DEPENDENCIES)
    if replay:
        scripts = (*REPLAY_SCRIPTS, *REPLAY_DEPENDENCIES)
    if replay_reports:
        scripts += (*REPORT_SCRIPTS, *REPORT_DEPENDENCIES)
    yield 'backend', (Path(__file__).name, *scripts)
    if continuity or recovery:
        yield 'continuity', (*CONTINUITY_SCRIPTS, *CONTINUITY_DEPENDENCIES)
    if recovery:
        yield 'recovery', (*RECOVERY_SCRIPTS, *RECOVERY_DEPENDENCIES)


def selected_scripts(continuity=False, recovery=False, repair=False, replay=False, replay_reports=False):
    groups = script_groups(continuity, recovery, repair, replay, replay_reports)
    return tuple(dict.fromkeys(name for _, names in groups for name in names))


def checks_directory(continuity=False, recovery=False, repair=False, replay=False, replay_reports=False):
    entry = isolated(Path(__file__))
    checks = entry.parent
    for group, names in script_groups(continuity, recovery, repair, replay, replay_reports):
        try:
            for name in names:
                expect(checks / name, stat.S_ISREG)
        except OSError:
            raise InvalidInput(f'Required sibling {group} check scripts are unavailable') from None
    return checks


def script_digest(checks, names):
    checks = isolated(checks)
    expect(checks, stat.S_ISDIR)
    digest = hashlib.sha256()
    for name in names:
        path = checks / name
        expect(path, stat.S_ISREG)
        content = hashlib.sha256()
        with path.open('rb') as stream:
            for block in iter(lambda: stream.read(1024 * 1024), b''):
                content.update(block)
        digest.update(name.encode('utf-8') + b'\0' + content.digest())
    return digest.hexdigest()


def scripts_match(checks, names, pinned):
    try:
        return script_digest(checks, names) == pinned
    except (InvalidInput, OSError):
        return False


def child_environment(directory):
    env = {key: value for key, value in os.environ.items() if key.upper() in SYSTEM_ENV}
    env.update(TEMP=str(directory), TMP=str(directory), TMPDIR=str(directory), GIT_ALLOW_PROTOCOL='file',
               GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', GIT_TERMINAL_PROMPT='0')
    return env


def terminate_group(process, env):
    if process.poll() is not None:
        return
    if os.name == 'nt':
        system = next((value for name, value in env.items() if name.upper() == 'SYSTEMROOT'), None)
        try:
            if system:
                subprocess.run([Path(system) / 'System32' / 'taskkill.exe', '/F', '/T', '/PID', str(process.pid)],
                               stdin=subprocess.DEVNULL, capture_output=True, check=False, timeout=10)
        except (OSError, subprocess.TimeoutExpired):
            pass
        if process.poll() is None:
            process.kill()
    else:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    process.wait(timeout=10)


def launch(command, directory, env, timeout):
    flags = {'creationflags': subprocess.CREATE_NEW_PROCESS_GROUP} if os.name == 'nt' else {'start_new_session': True}
    with subprocess.Popen(command, cwd=directory, env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, **flags) as process:
        try:
            stdout, stderr = process.communicate(timeout=timeout)
        finally:
            terminate_group(process, env)
        return process.returncode, stdout.decode('utf-8', errors='replace'), stderr.decode('utf-8', errors='replace')


def pilot_startup(line):
    match = re.fullmatch(r'初始化完成 pilot · http://127\.0\.0\.1:([1-9][0-9]{0,4})', line)
    return match is not None and int(match[1]) <= 65535


def lab_evidence(stdout, stderr):
    if stderr:
        return False
    oid = r'([0-9a-f]{40}|[0-9a-f]{64})'
    match = re.fullmatch(
        rf'H3 blocked base/goal/branch drift and stale CAS, rebuilt from {oid}\n'
        rf'H4 rejected 12/10 \({oid} \+ {oid}\), rechecked 10/10 tree {oid}\n'
        rf'H5 observed merge #5 {oid}, revert #8 {oid}, preserved {oid}, simulated publish/rollback 1/1\n'
        r'H6 blocked duplicate claim and external edits, preserved both worktrees\n',
        stdout.replace('\r\n', '\n'),
    )
    if match is None:
        return False
    digests = match.groups()
    return len({len(value) for value in digests}) == 1 and all(value.strip('0') for value in digests)


@dataclass(frozen=True)
class Phase:
    name: str
    command: tuple
    inputs: tuple
    markers: tuple = ()
    prefixes: tuple = ()
    timeout: int = 300
    records: tuple = ()
    test_count: int = 0
    exclusive_prefixes: tuple = ()
    terminal_marker: str = ''
    pilot_start: bool = False
    exact_markers: bool = False

    def verified(self, stdout, stderr):
        if self.name == 's5b':
            return lab_evidence(stdout, stderr)
        if self.exact_markers:
            stdout = stdout.replace('\r\n', '\n')
            if self.pilot_start:
                first, _, stdout = stdout.partition('\n')
                if not pilot_startup(first):
                    return False
            return not stderr and stdout == '\n'.join((*self.markers, ''))
        lines = stdout.splitlines()
        if self.terminal_marker:
            if self.pilot_start:
                if len(lines) != 2:
                    return False
                if not pilot_startup(lines[0]):
                    return False
                lines = lines[1:]
            return lines == [self.terminal_marker] and not stderr
        if self.test_count:
            output = [line for line in stderr.splitlines() if line.strip()]
            count = self.test_count
            pattern = rf'Ran {count} tests in [0-9]+(?:\.[0-9]+)?s'
            return (not stdout and stderr.endswith('\n') and len(output) == 4
                    and output[0] == '.' * count and re.fullmatch(r'-+', output[1]) is not None
                    and re.fullmatch(pattern, output[2]) is not None and output[3] == 'OK')
        evidence = lines + stderr.splitlines()
        return (all(lines.count(marker) == 1 for marker in self.markers)
                and all(sum(line.startswith(prefix) for line in lines) == 1 for prefix in self.prefixes)
                and all(sum(line.lstrip().startswith(prefix) for line in evidence) == expected
                        for prefix, expected in self.exclusive_prefixes)
                and (not self.records or records_match(lines, self.records)))


def unique_json_object(pairs):
    value = dict(pairs)
    if len(value) != len(pairs):
        raise ValueError('Duplicate JSON key in scenario evidence')
    return value


def same_json_value(actual, expected):
    if type(actual) is not type(expected):
        return False
    if isinstance(expected, list):
        return len(actual) == len(expected) and all(same_json_value(a, b) for a, b in zip(actual, expected))
    if isinstance(expected, dict):
        return actual.keys() == expected.keys() and all(same_json_value(actual[key], value)
                                                        for key, value in expected.items())
    return actual == expected


def records_match(lines, expected):
    try:
        records = [json.loads(line, object_pairs_hook=unique_json_object)
                   for line in lines if line.lstrip().startswith('{')]
    except (ValueError, RecursionError):
        return False
    return len(records) == len(expected) and all(
        isinstance(record, dict)
        and all(key in record and same_json_value(record[key], value) for key, value in fields.items())
        for record, fields in zip(records, expected)
    )


def batch_resume_phases(checks, python, host):
    return (
        Phase('batch-resume-pilot', (*python, checks / SCRIPTS[1], host), ('host','batch'), (
            'PASS real Pilot, lost successful POST, one fault, restart reconciliation and stale snapshot refusal',
            'PASS real Pilot, same green batch ID and different successful probe refuses fresh and pending publication',
        )),
        Phase('batch-resume-tests', (*python, '-m','unittest','discover','-s',checks,'-p',SCRIPTS[2]), ('batch',),
              test_count=11),
    )


def phases(checks, programs, pinned):
    python = (sys.executable, '-I', '-B', '-X', 'utf8')
    host, batch, lab, fixture = (programs[name] for name in ('host', 'batch', 'lab', 'fixture'))
    return (
        Phase('s712-escalation', (*python, checks / SCRIPTS[0], host, fixture), ('host','fixture'), (
            f'host {pinned["host"]} fixture {pinned["fixture"]}',
            'S7.12 decisions pilot: L0, stale and non-controller rejection, replay, one same-cause case',
            'S7.13a parent pilot: 13 calls, parent signed, repair=False',
            'S7.13a parent pilot: 16 calls, parent signed, repair=True',
            'S7.12 invalid design pilot: PASS kept at acceptance after 409, explicit return recorded',
            'S7.12 design replacement pilot: duplicate blocked split, old signature retained, new design awaits approval',
        ), timeout=600),
        *batch_resume_phases(checks, python, host),
        Phase('smoke', (*python, checks / SCRIPTS[3], host, fixture), ('host','batch','fixture'), (
            'PASS branch isolation, concurrent fixed suite, interaction, conflict, retry and repair',
            'PASS full repair linked to original issue, dependency unblamed, persisted through restart',
            'PASS no success tickets, one issue per failed batch, stale/tampered evidence and restart',
            'PASS issue dispatched, checked and independently reviewed, no auto-sign',
        ), timeout=600),
        Phase('remote-events', (*python, checks / SCRIPTS[4], batch), ('batch',), (
            'PASS real two-parent Git fixture, original batch protocol, bound event replay and conflict refusal',
        )),
        Phase('s5b', (lab, 's5b'), ('lab',)),
    )


def continuity_phases(checks, programs, pinned, version):
    python = (sys.executable, '-I', '-B', '-X', 'utf8')
    host, fixture = programs['host'], programs['fixture']
    host_marker = f'host {pinned["host"]}'
    fixture_marker = f'{host_marker} fixture {pinned["fixture"]}'
    handoff = ('S7.14b 通过 ·',)
    previous_args = ()
    role_inputs = ('host',)
    delegate_rows = tuple(
        dict(synthetic=True, scenario=scenario, jobs=jobs, channel_used=0, runs=0)
        for scenario, jobs in (('permissions', 0), ('withdrawals', 0), ('generations', 0),
                               ('withdraw_with_job', 1), ('verify_with_job', 1))
    )
    if 'previous' in programs:
        previous_args = ('--previous', programs['previous'])
        role_inputs += ('previous',)
        handoff += ('S7.14b 跨版本通过 ·',)
        delegate_rows += (dict(synthetic=True, scenario='downgrade', previous=PREVIOUS_VERSION,
                               jobs=0, channel_used=0, runs=0),)
    return (
        Phase('s714-handoff', (*python, checks / CONTINUITY_SCRIPTS[0], host, *previous_args),
              role_inputs, prefixes=handoff),
        Phase('s714-settle', (*python, checks / CONTINUITY_SCRIPTS[1], host, fixture),
              ('host', 'fixture'), markers=(fixture_marker,), timeout=600,
              records=(dict(synthetic=True, job=1, attempt=1, process_interruptions=2,
                            accepted=[1, 2], codex_calls=6, quota_used=6),)),
        Phase('s715-roles', (*python, checks / CONTINUITY_SCRIPTS[2], host), ('host',),
              markers=(host_marker,), records=(dict(synthetic=True, incident=1, reports=2, verified=1,
                                                    observer_revoked=True, jobs=0, channel_used=0, runs=0),)),
        Phase('s715-delegate', (*python, checks / CONTINUITY_SCRIPTS[3], host, *previous_args),
              role_inputs, markers=(host_marker,), records=delegate_rows),
        Phase('s715-boundary', (*python, checks / CONTINUITY_SCRIPTS[4], host, fixture),
              ('host', 'fixture'), prefixes=('S7.15c selfhost 通过 ·', 'S7.15c pilot 通过 ·')),
        Phase('s715-discover', (*python, checks / CONTINUITY_SCRIPTS[5], host), ('host',),
              markers=(host_marker,), records=(
                  dict(synthetic=True, scenario='repair_assignment_discovery', jobs=0, channel_used=0, runs=0),
                  dict(synthetic=True, scenario='repair_assignment_hidden_with_job', jobs=1, channel_used=0, runs=0),
              )),
        Phase('s77', (*python, checks / CONTINUITY_SCRIPTS[6], host, fixture, '--expected-version', version),
              ('host', 'fixture'), timeout=600, prefixes=(
                  'A: canonical identity,', 'B: shared parent budget,', 'C: unresolved dependencies,',
                  'D: two-pool admission,', 'E: A1 waiting at work,', 'E: A1 waiting at check,',
                  'E: deadline once', 'F: expired in-flight permit', 'F: sealed launch,',
                  'G: unauthorized P0 rejected,', 'G: cycle rejected,', 'H: same cause merged,',
              )),
    )


def recovery_phases(checks, programs, version):
    python = (sys.executable, '-I', '-B', '-X', 'utf8')
    host, fixture = programs['host'], programs['fixture']
    inbox_args = ()
    inbox_inputs = ('host', 'batch')
    inbox_markers = (
        'S7.16a 通过 · 合成 PR 原号绑定、乱序查回、冷重开与 CLI 对照，无派发',
        'S7.16a selfhost 通过 · 合格原报告仍拒收两种 Pilot 观察操作',
    )
    if 'previous_pr' in programs:
        inbox_args = ('--previous', programs['previous_pr'])
        inbox_inputs += ('previous_pr',)
        inbox_markers += ('S7.16a 跨版本通过 · 5.46.0 只读探测拒绝新版账本',)
    return (
        Phase('s714-receipt-actions', (*python, checks / RECOVERY_SCRIPTS[0], host, fixture),
              ('host', 'fixture'), markers=(
                  'PASS accept: durable successful receipt',
                  'PASS return: durable successful receipt',
                  'PASS retry: durable successful receipt',
                  'PASS split: rejection and absent receipt only',
              ), prefixes=('PASS accept:', 'PASS return:', 'PASS retry:', 'PASS split:'), timeout=600),
        Phase('s715-scope', (*python, checks / RECOVERY_SCRIPTS[1], host, '--expected-version', version),
              ('host',), records=(
                  dict(synthetic=True, scenario='health_affected_count', jobs=2, affected=1,
                       observer_read_only=True, channel_used=0, runs=0),
                  dict(synthetic=True, scenario='parallel_repair_scope', jobs=0, withdrawn=1,
                       verified=2, channel_used=0, runs=0),
              )),
        Phase('s716-inbox', (*python, checks / RECOVERY_SCRIPTS[2], host, *inbox_args),
              inbox_inputs, markers=inbox_markers, timeout=600),
        Phase('pr-receipt-tests', (*python, checks / RECOVERY_SCRIPTS[3]), (), test_count=20),
        Phase('pr-process-tests', (*python, checks / RECOVERY_SCRIPTS[4]), (), test_count=2),
        Phase('s716-receipt', (*python, checks / RECOVERY_SCRIPTS[5], host), ('host', 'batch'),
              markers=(
                  'S7.16b 通过 · 单次发送、断线后原回执查效与冷重开，无派发',
                  'S7.16d 通过 · 批量查效冷重开保留终态，不新增投递',
                  'S7.16e 通过 · 首次原信封复核拒绝串回的 200 和 409，无重发',
                  'S7.16l 通过 · 查效期间检查点漂移拒写，保留原件并停止查效，无重发',
                  'S7.16n 通过 · 收件目录换位拒绝重发，原址恢复只查原件',
              ), exact_markers=True, pilot_start=True, timeout=600),
        Phase('pr-audit-tests', (*python, checks / RECOVERY_SCRIPTS[6]), (),
              test_count=5),
        Phase('s716-audit', (*python, checks / RECOVERY_SCRIPTS[7], host, '--expected-version', version),
              ('host', 'batch'), terminal_marker='S7.16f 通过 · 历史回执逐条只读核对，无重发',
              pilot_start=True, timeout=600),
        Phase('pr-sweep-tests', (*python, checks / RECOVERY_SCRIPTS[8]), (),
              test_count=19),
        Phase('pr-pages-tests', (*python, checks / RECOVERY_SCRIPTS[9]), (),
              test_count=14),
        Phase('s716-pages', (*python, checks / RECOVERY_SCRIPTS[10], host, '--expected-version', version),
              ('host', 'batch'), terminal_marker='S7.16q 通过 · 未决窗口落盘后中断，冷启只确认末条，下一轮从头查，无重发',
              pilot_start=True, timeout=600),
    )


def repair_phases(checks, programs, version):
    python = (sys.executable, '-I', '-B', '-X', 'utf8')
    host, batch, fixture = (programs[name] for name in ('host', 'batch', 'fixture'))
    version_args = ('--expected-version', version)
    receipt_markers = (
        'S7.18a 处置岗通过 · 断线原号查效，同号分岗隔离，退回后接续',
        'S7.18a 复验岗通过 · 断线原号查效，冷重开及换证隔离',
    )
    receipt_inputs = ('host',)
    receipt_counts = (('S7.18a 旧版对照', 1),
                      ('S7.18a 跨版', int('previous_repair' in programs)))
    baseline = ()
    if 'previous_repair' in programs:
        baseline = ('--baseline', programs['previous_repair'])
        receipt_inputs += ('previous_repair',)
        receipt_markers += (
            'S7.18a 旧版对照通过 · 5.47.0 本岗只支持按号查回执',
            f'S7.18a 跨版只读通过 · 5.47.0 回读已停机的 {version} 账本，原件与水位不变',
        )
    else:
        receipt_markers += ('S7.18a 旧版对照跳过 · 未提供受信 5.47.0 宿主',)
    return (
        *batch_resume_phases(checks, python, host),
        Phase('repair-receipt-tests', (*python, checks / REPAIR_SCRIPTS[0]), (), test_count=6),
        Phase('s718-receipt', (*python, checks / REPAIR_SCRIPTS[1], host, *version_args, *baseline),
              receipt_inputs, markers=receipt_markers,
              exclusive_prefixes=receipt_counts, timeout=600),
        Phase('s718-parallel', (*python, checks / REPAIR_SCRIPTS[2], host, *version_args), ('host',),
              markers=('S7.18b 通过 · 同岗双故障分别查效，原查无未重发，两池分步恢复，无派发',
                       'S7.18b 双票通过 · 原票独立，新版本逐案复验与批量查效，无派发'), timeout=600),
        Phase('s719-plan', (*python, checks / REPAIR_SCRIPTS[3], host, fixture, *version_args),
              ('host', 'batch', 'fixture'),
              markers=('S7.19a pilot 通过 · 修订计划只读验证，无派发',
                       'S7.19a selfhost 通过 · 修订计划只读验证，无派发'), timeout=600),
        Phase('repair-binding', (*python, checks / REPAIR_SCRIPTS[4], batch), ('batch',),
              markers=('PASS exact diagnosed report proof, same-tip variants, malformed and missing proof refusal',),
              timeout=600),
        Phase('revision-inspection', (*python, checks / REPAIR_SCRIPTS[5], batch), ('batch',),
              terminal_marker='PASS revision inspection: baseline, staged, conflict and preservation without writes',
              timeout=600),
        Phase('repair-handoff-tests',
              (*python, '-m', 'unittest', 'discover', '-s', checks, '-p', REPAIR_SCRIPTS[6]), (),
              test_count=9),
        Phase('s719-handoff', (*python, checks / REPAIR_SCRIPTS[7], host, fixture, *version_args),
              ('host', 'batch', 'fixture'),
              markers=(
                  'PASS Pilot repair handoff: exact report, dependency wait, link race and restart without dispatch',
                  'PASS Pilot repair handoff: missing revision preserves only its PR without writes',
              ), exact_markers=True, timeout=600),
    )


def replay_phases(checks, programs, version):
    python = (sys.executable, '-I', '-B', '-X', 'utf8')
    common = (programs['host'], programs['fixture'], '--expected-version', version)
    inputs = ('host', 'batch', 'fixture')
    packet_inputs, baseline = inputs, ()
    labels = ('pilot', 'selfhost')
    if 'previous_replay' in programs:
        baseline = ('--baseline', programs['previous_replay'])
        packet_inputs += ('previous_replay',)
        labels += ('baseline',)
    packet = tuple(f'S7.20a {label} 通过 · 独立 Pilot/自托管边界，无派发' for label in labels)
    selected = (
        Phase('s720-packet', (*python, checks / REPLAY_SCRIPTS[0], *common, *baseline),
              packet_inputs, markers=packet, exact_markers=True, timeout=600),
        Phase('s720-replay', (*python, checks / REPLAY_SCRIPTS[1], *common), inputs,
              markers=('PASS Pilot replay: isolated revision, divergence, restart and no dispatch',),
              exact_markers=True, timeout=600),
        Phase('s720-resume', (*python, checks / REPLAY_SCRIPTS[2], *common), inputs,
              markers=('PASS Pilot replay receipt: lost final read, cold history and no rerun',
                       'PASS S7.20f replay intent: replaced and sibling directories cannot rerun'),
              exact_markers=True, timeout=600),
    )
    if 'previous_report' in programs:
        dispute_markers = (f'PASS S7.22b {version}: unresolved and different block acceptance, '
                           'matched permits explicit acceptance',)
        if tuple(map(int, version.split('.'))) >= (5, 51, 3):
            dispute_markers += (
                f'PASS S7.22o {version}: disputed in-flight work receipt preserved without another claim',
            )
        selected += (
            Phase('s722-replay', (*python, checks / REPORT_SCRIPTS[0], *common,
                                  '--baseline', programs['previous_report']), (*inputs, 'previous_report'),
                  markers=(
                      'PASS Pilot replay report: unresolved, matched, divergent, restart and no dispatch',
                      'PASS replay report boundaries: selfhost refusal and 5.50.0 offline reader rejection',
                  ), exact_markers=True, timeout=600),
            Phase('s722-dispute', (*python, checks / REPORT_SCRIPTS[1], *common), inputs,
                  markers=dispute_markers, exact_markers=True, timeout=600),
            Phase('replay-relay-tests', (*python, checks / REPORT_SCRIPTS[2]), (),
                  test_count=11),
            Phase('replay-reserved-tests', (*python, checks / REPORT_SCRIPTS[3]), (),
                  test_count=11),
            Phase('replay-start-tests', (*python, checks / REPORT_SCRIPTS[4]), (),
                  test_count=6),
            Phase('s722-relay', (*python, checks / REPORT_SCRIPTS[5], *common), inputs,
                  markers=('PASS S7.22d replay relay: different confirmed, matched pending, restart without resend',
                           'PASS S7.22i guarded replay: unresolved required, version drift retains reservation without worker',
                           'PASS S7.22j replay start: original receipt confirmed after restart, unsent request remains pending',
                           'PASS S7.22k replay follow: original receipt gates one worker and one result send, cold lookup only',
                           'PASS S7.22m replay result ready: cold history permits one deferred send, restart without rerun or resend'),
                  exact_markers=True, timeout=600),
        )
    return selected


def run_phase(phase, directory, programs, pinned):
    start = time.monotonic()
    result = {'phase':phase.name, 'started':False, 'exit_ok':False, 'evidence_ok':False, 'programs_unchanged':False}
    error = None
    if not digest_matches(programs, pinned, phase.inputs):
        error = 'program digest changed before launch'
    else:
        env = child_environment(directory)
        if phase.test_count and 'batch' in phase.inputs:
            env['WORKFLOW_BATCH_TEST_ENGINE'] = str(programs['batch'])
        try:
            code, stdout, stderr = launch(phase.command, directory, env, phase.timeout)
            result.update(started=True, exit_ok=code == 0, evidence_ok=phase.verified(stdout, stderr))
            if code != 0:
                error = f'exit status {code}'
            elif not result['evidence_ok']:
                error = 'expected scenario evidence missing or repeated'
        except subprocess.TimeoutExpired:
            result['started'] = True
            error = 'scenario timed out'
        except OSError:
            error = 'scenario launch or process cleanup failed'
        result['programs_unchanged'] = digest_matches(programs, pinned, phase.inputs)
        if not result['programs_unchanged']:
            error = 'program digest changed during scenario'
    result['passed'] = error is None
    result['seconds'] = round(time.monotonic()-start, 3)
    if error:
        print(f'{phase.name}: {error}', file=sys.stderr, flush=True)
    return result


def report_destination(path, checks):
    target = isolated(path)
    require(not target.is_relative_to(checks.parent), 'Place the report outside the source checkout')
    require(not os.path.lexists(target), 'The report path must not exist')
    return target


def read_version(program, directory, *, strict=False):
    code, stdout, stderr = launch((program, '--version'), directory, child_environment(directory), timeout=15)
    if strict and stderr:
        return None
    segment = r'(?:0|[1-9][0-9]{0,8})' if strict else r'[0-9]+'
    suffix = r'\r?\n' if strict else r'\s*'
    number = r'\.'.join((segment,) * 3)
    version = re.fullmatch(r'KMOrchestrator（KanaMemoryOrchestrator） (' + number + ')' + suffix, stdout)
    return version[1] if code == 0 and version is not None else None


def run(args):
    start = time.monotonic()
    require(sys.version_info >= (3, 12) and __debug__, 'Use Python 3.12 or later with assertions enabled')
    suite = getattr(args, 'suite', 's713')
    recovery = suite == 'recovery'
    repair = suite == 'repair'
    replay = suite == 'replay'
    continuity = suite in ('continuity', 'recovery')
    previous_repair = getattr(args, 'previous_repair', None)
    previous_replay = getattr(args, 'previous_replay', None)
    previous_report = getattr(args, 'previous_report', None)
    previous_pr = getattr(args, 'previous_pr', None)
    previous = getattr(args, 'previous', None)
    if previous is not None:
        require(continuity and previous.is_absolute(),
                '--previous requires continuity or recovery and an absolute path')
    if previous_pr is not None:
        require(recovery and previous_pr.is_absolute(), '--previous-pr requires recovery and an absolute path')
    if previous_repair is not None:
        require(repair and previous_repair.is_absolute(),
                '--previous-repair requires repair and an absolute path')
    if previous_replay is not None:
        require(replay and previous_replay.is_absolute(),
                '--previous-replay requires replay and an absolute path')
    if previous_report is not None:
        require(replay and previous_report.is_absolute(),
                '--previous-report requires replay and an absolute path')
    checks = checks_directory(continuity, recovery, repair, replay, replay_reports=previous_report is not None)
    script_names = selected_scripts(continuity, recovery, repair, replay, replay_reports=previous_report is not None)
    scripts_sha256 = script_digest(checks, script_names)
    host = isolated(args.host)
    expected = 'workflow.exe' if os.name == 'nt' else 'workflow'
    require(host.name.casefold() == expected, 'Specify the prebuilt workflow executable')
    programs = {'host':host, 'batch':host.with_name('workflow-batch'+host.suffix)}
    if not (repair or replay):
        programs['lab'] = host.with_name('workflow-lab'+host.suffix)
    programs['fixture'] = isolated(args.fixture)
    if previous is not None:
        programs['previous'] = isolated(previous)
        require(programs['previous'] != host, 'Specify a distinct trusted 5.45.0 host')
    if previous_pr is not None:
        programs['previous_pr'] = isolated(previous_pr)
        require(programs['previous_pr'] not in (host, programs.get('previous')),
                'Specify a distinct trusted 5.46.0 PR host')
    if previous_repair is not None:
        programs['previous_repair'] = isolated(previous_repair)
        require(programs['previous_repair'] != host, 'Specify a distinct trusted 5.47.0 repair host')
    if previous_replay is not None:
        programs['previous_replay'] = isolated(previous_replay)
        require(programs['previous_replay'] != host, 'Specify a distinct trusted 5.49.0 replay host')
    if previous_report is not None:
        programs['previous_report'] = isolated(previous_report)
        require(programs['previous_report'] not in (host, programs.get('previous_replay')),
                'Specify a distinct trusted 5.50.0 report host')
    pinned = {name: binary(path, synthetic=name == 'fixture') for name, path in programs.items()}
    require(len(set(pinned.values())) == len(programs),
            'Supply distinct compiled executables including the previous host' if any(
                item is not None for item in (previous, previous_pr, previous_repair, previous_replay, previous_report))
            else ('Supply distinct compiled repair executables' if repair
                  else 'Supply distinct compiled replay executables' if replay
                  else 'Supply four different compiled executables'))
    destination = report_destination(args.report, checks) if args.report else None
    temp_root = isolated(Path(tempfile.gettempdir()))
    expect(temp_root, stat.S_ISDIR)
    require(not temp_root.is_relative_to(checks.parent), 'The temporary directory must be outside the source checkout')
    with tempfile.TemporaryDirectory(prefix='s713-', dir=temp_root) as temporary:
        root = Path(temporary)
        if replay:
            require(digest_matches(programs, pinned, ('host',)), 'Candidate host changed before the version check')
        version = read_version(host, root, strict=True) if replay else read_version(host, root)
        require(version is not None, 'Could not read the local host version')
        if replay:
            numbers = tuple(map(int, version.split('.')))
            require(numbers >= (5, 50, 0), 'Replay requires host version 5.50.0 or later')
            if previous_report is not None:
                require(numbers >= (5, 51, 0), 'Replay reports require host version 5.51.0 or later')
            require(digest_matches(programs, pinned, ('host',)), 'Candidate host changed during the version check')
            phases_to_run = replay_phases(checks, programs, version)
        else:
            phases_to_run = repair_phases(checks, programs, version) if repair else phases(checks, programs, pinned)
        if 'previous' in programs:
            require(version != PREVIOUS_VERSION, 'Previous and candidate host versions must differ')
            require(digest_matches(programs, pinned, ('previous',)), 'Previous host changed before the version check')
            require(read_version(programs['previous'], root) == PREVIOUS_VERSION,
                    'Previous host must report version 5.45.0')
            require(digest_matches(programs, pinned, ('previous',)), 'Previous host changed during the version check')
        if 'previous_pr' in programs:
            require(version != PREVIOUS_PR_VERSION, 'Previous PR and candidate host versions must differ')
            require(digest_matches(programs, pinned, ('previous_pr',)), 'Previous PR host changed before the version check')
            require(read_version(programs['previous_pr'], root) == PREVIOUS_PR_VERSION,
                    'Previous PR host must report version 5.46.0')
            require(digest_matches(programs, pinned, ('previous_pr',)), 'Previous PR host changed during the version check')
        if 'previous_repair' in programs:
            require(version != PREVIOUS_REPAIR_VERSION, 'Previous repair and candidate host versions must differ')
            require(digest_matches(programs, pinned, ('previous_repair',)),
                    'Previous repair host changed before the version check')
            require(read_version(programs['previous_repair'], root) == PREVIOUS_REPAIR_VERSION,
                    'Previous repair host must report version 5.47.0')
            require(digest_matches(programs, pinned, ('previous_repair',)),
                    'Previous repair host changed during the version check')
        for previous_kind, expected_version in (('replay', PREVIOUS_REPLAY_VERSION), ('report', PREVIOUS_REPORT_VERSION)):
            baseline = f'previous_{previous_kind}'
            if baseline in programs:
                require(digest_matches(programs, pinned, (baseline,)),
                        f'Previous {previous_kind} host changed before the version check')
                require(read_version(programs[baseline], root, strict=True) == expected_version,
                        f'Previous {previous_kind} host must report version {expected_version}')
                require(digest_matches(programs, pinned, (baseline,)),
                        f'Previous {previous_kind} host changed during the version check')
        if continuity:
            phases_to_run += continuity_phases(checks, programs, pinned, version)
        if recovery:
            phases_to_run += recovery_phases(checks, programs, version)
        results = []
        scripts_unchanged = True
        for index, phase in enumerate(phases_to_run, 1):
            if continuity or repair or replay:
                progress = f'[{index}/{len(phases_to_run)}] {phase.name}'
                phase_start = time.monotonic()
                print(f'{progress} started', file=sys.stderr, flush=True)
            row = None
            try:
                if not scripts_match(checks, script_names, scripts_sha256):
                    row = dict(phase=phase.name, started=False, exit_ok=False, evidence_ok=False,
                               programs_unchanged=digest_matches(programs, pinned, phase.inputs),
                               scripts_unchanged=False, passed=False, seconds=0)
                else:
                    work = root / str(index)
                    work.mkdir()
                    row = run_phase(phase, work, programs, pinned)
                    row['scripts_unchanged'] = scripts_match(checks, script_names, scripts_sha256)
                scripts_unchanged = row['scripts_unchanged']
                if not scripts_unchanged:
                    row['passed'] = False
                    print(f'{phase.name}: check script digest changed', file=sys.stderr, flush=True)
                results.append(row)
            finally:
                if continuity or repair or replay:
                    elapsed = time.monotonic() - phase_start
                    outcome = 'passed' if row is not None and row['passed'] else 'failed'
                    print(f'{progress} {outcome} in {elapsed:.3f}s', file=sys.stderr, flush=True)
            if not scripts_unchanged or (replay and not row['passed']):
                break
        if replay:
            stable_programs = {name: digest_matches(programs, pinned, (name,)) for name in programs}
            stable = all(stable_programs.values())
        else:
            stable = digest_matches(programs, pinned, programs)
        final_scripts_match = scripts_match(checks, script_names, scripts_sha256)
        if scripts_unchanged and not final_scripts_match:
            results[-1].update(scripts_unchanged=False, passed=False)
            print('check script digest changed by the end of acceptance', file=sys.stderr, flush=True)
        scripts_unchanged = scripts_unchanged and final_scripts_match
    if not stable:
        print('program digest changed by the end of acceptance', file=sys.stderr, flush=True)
    result = {'version':version, 'sha256':pinned, 'phases':results, 'programs_unchanged':stable,
              'scripts_sha256':scripts_sha256, 'scripts_unchanged':scripts_unchanged,
              'passed':stable and scripts_unchanged and all(row['passed'] for row in results),
              'seconds':round(time.monotonic()-start, 3)}
    if continuity:
        result.update(suite=suite, cross_version='skipped')
        if 'previous' in programs:
            cross_phases = {row['phase']: row['passed'] for row in results}
            cross_ok = (scripts_unchanged and cross_phases.get('s714-handoff', False)
                        and cross_phases.get('s715-delegate', False)
                        and digest_matches(programs, pinned, ('host', 'previous')))
            result.update(cross_version='passed' if cross_ok else 'failed', previous_version=PREVIOUS_VERSION)
            result['passed'] = result['passed'] and cross_ok
    if recovery:
        result['pr_cross_version'] = 'skipped'
        if 'previous_pr' in programs:
            inbox_ok = next((row['passed'] for row in results if row['phase'] == 's716-inbox'), False)
            pr_cross_ok = scripts_unchanged and inbox_ok and digest_matches(programs, pinned, ('host', 'previous_pr'))
            result['pr_cross_version'] = 'passed' if pr_cross_ok else 'failed'
            result['passed'] = result['passed'] and pr_cross_ok
    if repair:
        result.update(suite='repair', repair_cross_version='skipped')
        if 'previous_repair' in programs:
            receipt_ok = next((row['passed'] for row in results if row['phase'] == 's718-receipt'), False)
            cross_ok = scripts_unchanged and receipt_ok and digest_matches(programs, pinned, ('host', 'previous_repair'))
            result.update(repair_cross_version='passed' if cross_ok else 'failed',
                          previous_repair_version=PREVIOUS_REPAIR_VERSION)
            result['passed'] = result['passed'] and cross_ok
    if replay:
        result.update(suite='replay', replay_cross_version='skipped', report_cross_version='skipped')
        passed_phases = {row['phase']: row['passed'] for row in results}
        phase_inputs = {phase.name: phase.inputs for phase in phases_to_run}
        for kind, comparison, old_version in (
            ('replay', 's720-packet', PREVIOUS_REPLAY_VERSION),
            ('report', 's722-replay', PREVIOUS_REPORT_VERSION),
        ):
            if f'previous_{kind}' in programs:
                result[f'previous_{kind}_version'] = old_version
                if not scripts_unchanged:
                    result[f'{kind}_cross_version'] = 'failed'
                elif comparison in passed_phases:
                    cross_ok = passed_phases[comparison] and all(stable_programs[name] for name in phase_inputs[comparison])
                    result[f'{kind}_cross_version'] = 'passed' if cross_ok else 'failed'
    if destination is not None:
        with report_destination(destination, checks).open('x', encoding='ascii', newline='\n') as report:
            json.dump(result, report, ensure_ascii=True, indent=2)
            report.write('\n')
    print(json.dumps(result, ensure_ascii=True), flush=True)
    return 0 if result['passed'] else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('host', metavar='WORKFLOW', type=Path, help='prebuilt host beside workflow-batch (workflow-lab required except for repair or replay)')
    parser.add_argument('fixture', metavar='FIXTURE', type=Path, help='prebuilt executor compiled from checks/s7_fixture.rs')
    parser.add_argument('--report', type=Path, help='new path for a redacted JSON summary')
    parser.add_argument('--suite', choices=('s713', 'continuity', 'recovery', 'repair', 'replay'), default='s713')
    parser.add_argument('--previous', type=Path, help='absolute path to a trusted 5.45.0 host for continuity checks')
    parser.add_argument('--previous-pr', type=Path, help='absolute path to a trusted 5.46.0 host for recovery checks')
    parser.add_argument('--previous-repair', type=Path,
                        help='absolute path to a trusted 5.47.0 host for repair checks')
    parser.add_argument('--previous-replay', type=Path,
                        help='absolute path to a trusted 5.49.0 host for replay checks')
    parser.add_argument('--previous-report', type=Path,
                        help='absolute path to a trusted 5.50.0 host to add the replay report and dispute checks')
    args = parser.parse_args()
    try:
        return run(args)
    except InvalidInput as exc:
        print(str(exc), file=sys.stderr)
    except (OSError, subprocess.TimeoutExpired):
        print('Could not prepare isolated acceptance or write its summary', file=sys.stderr)
    except KeyboardInterrupt:
        print('Acceptance interrupted', file=sys.stderr)
        return 130
    return 2


if __name__ == '__main__':
    sys.exit(main())
