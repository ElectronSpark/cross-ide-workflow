"""Run the S7.13h backend checks with prebuilt, trusted local binaries."""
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


def checks_directory():
    checks = Path(__file__).resolve(strict=True).parent
    require(all((checks / script).is_file() for script in SCRIPTS), 'Required sibling backend check scripts are unavailable')
    return checks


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


@dataclass(frozen=True)
class Phase:
    name: str
    command: tuple
    inputs: tuple
    markers: tuple = ()
    unit_tests: bool = False
    prefixes: tuple = ()
    timeout: int = 300

    def verified(self, stdout, stderr):
        lines = stdout.splitlines()
        if self.unit_tests:
            output = stderr.splitlines()
            return (sum(re.fullmatch(r'Ran 11 tests in [0-9]+(?:\.[0-9]+)?s', line) is not None
                        for line in output) == 1 and output.count('OK') == 1)
        return (all(lines.count(marker) == 1 for marker in self.markers)
                and all(sum(line.startswith(prefix) for line in lines) == 1 for prefix in self.prefixes))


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
        Phase('batch-resume-pilot', (*python, checks / SCRIPTS[1], host), ('host','batch'), (
            'PASS real Pilot, lost successful POST, one fault, restart reconciliation and stale snapshot refusal',
            'PASS real Pilot, same green batch ID and different successful probe refuses fresh and pending publication',
        )),
        Phase('batch-resume-tests', (*python, '-m','unittest','discover','-s',checks,'-p',SCRIPTS[2]), ('batch',),
              unit_tests=True),
        Phase('smoke', (*python, checks / SCRIPTS[3], host, fixture), ('host','batch','fixture'), (
            'PASS branch isolation, concurrent fixed suite, interaction, conflict, retry and repair',
            'PASS full repair linked to original issue, dependency unblamed, persisted through restart',
            'PASS no success tickets, one issue per failed batch, stale/tampered evidence and restart',
            'PASS issue dispatched, checked and independently reviewed, no auto-sign',
        ), timeout=600),
        Phase('remote-events', (*python, checks / SCRIPTS[4], batch), ('batch',), (
            'PASS real two-parent Git fixture, original batch protocol, bound event replay and conflict refusal',
        )),
        Phase('s5b', (lab, 's5b'), ('lab',), prefixes=('H3 ', 'H4 ', 'H5 ', 'H6 ')),
    )


def run_phase(phase, directory, programs, pinned):
    start = time.monotonic()
    result = {'phase':phase.name, 'started':False, 'exit_ok':False, 'evidence_ok':False, 'programs_unchanged':False}
    error = None
    if not digest_matches(programs, pinned, phase.inputs):
        error = 'program digest changed before launch'
    else:
        env = child_environment(directory)
        if phase.unit_tests:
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


def run(args):
    start = time.monotonic()
    require(sys.version_info >= (3, 12) and __debug__, 'Use Python 3.12 or later with assertions enabled')
    checks = checks_directory()
    host = isolated(args.host)
    expected = 'workflow.exe' if os.name == 'nt' else 'workflow'
    require(host.name.casefold() == expected, 'Specify the prebuilt workflow executable')
    programs = {'host':host, 'batch':host.with_name('workflow-batch'+host.suffix),
                'lab':host.with_name('workflow-lab'+host.suffix), 'fixture':isolated(args.fixture)}
    pinned = {name: binary(path, synthetic=name == 'fixture') for name, path in programs.items()}
    require(len(set(pinned.values())) == len(programs), 'Supply four different compiled executables')
    destination = report_destination(args.report, checks) if args.report else None
    temp_root = isolated(Path(tempfile.gettempdir()))
    expect(temp_root, stat.S_ISDIR)
    require(not temp_root.is_relative_to(checks.parent), 'The temporary directory must be outside the source checkout')
    with tempfile.TemporaryDirectory(prefix='s713-', dir=temp_root) as temporary:
        root = Path(temporary)
        code, stdout, _ = launch((host, '--version'), root, child_environment(root), timeout=15)
        version = re.fullmatch(r'KMOrchestrator（KanaMemoryOrchestrator） ([0-9]+\.[0-9]+\.[0-9]+)\s*', stdout)
        require(code == 0 and version is not None, 'Could not read the local host version')
        results = []
        for index, phase in enumerate(phases(checks, programs, pinned), 1):
            work = root / str(index)
            work.mkdir()
            results.append(run_phase(phase, work, programs, pinned))
        stable = digest_matches(programs, pinned, programs)
    if not stable:
        print('program digest changed by the end of acceptance', file=sys.stderr, flush=True)
    result = {'version':version[1], 'sha256':pinned, 'phases':results, 'programs_unchanged':stable,
              'passed':stable and all(row['passed'] for row in results), 'seconds':round(time.monotonic()-start, 3)}
    if destination is not None:
        with report_destination(destination, checks).open('x', encoding='ascii', newline='\n') as report:
            json.dump(result, report, ensure_ascii=True, indent=2)
            report.write('\n')
    print(json.dumps(result, ensure_ascii=True), flush=True)
    return 0 if result['passed'] else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('host', metavar='WORKFLOW', type=Path, help='prebuilt host beside workflow-batch and workflow-lab')
    parser.add_argument('fixture', metavar='FIXTURE', type=Path, help='prebuilt executor compiled from checks/s7_fixture.rs')
    parser.add_argument('--report', type=Path, help='new path for a redacted JSON summary')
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
