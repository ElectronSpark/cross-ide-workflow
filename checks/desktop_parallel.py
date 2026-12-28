"""Run selected desktop browser regressions in fresh local Pilot instances."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, replace
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
from threading import Lock
from time import monotonic

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial
from s713_backend import InvalidInput, binary, isolated
from s79_actions import actions, setup as setup_actions
from s79_browser import browser
from s79_trees import setup as setup_trees
from s79_waits import setup as setup_topology


SCENARIOS = ('editor', 'race', 'trees', 'topology', 'resource_need')
MAX_JOBS = 3
SETUP = {'trees': setup_trees, 'topology': setup_topology, 'resource_need': setup_actions}
WORKER_LIMIT = 360
PHASES = ('init', 'setup', 'browser', 'postcheck')
MARKER = 'DESKTOP_WORKER'


@dataclass(frozen=True)
class Outcome:
    passed: bool
    phase: str = 'init'
    error: str = ''
    seconds: float = 0


def run_scenario(executable, scenario, width, stage):
    if not __debug__ or scenario not in SCENARIOS or width < 1024:
        raise ValueError('invalid isolated desktop scenario')
    stage('init')
    with trial(isolated(executable)) as pilot:
        pilot.request_timeout = 90
        before = pilot.status()
        assert before['mode'] == 'pilot' and before['pid'] == pilot.p.pid
        assert pilot.port != 17836 and not before['items']
        gateway = before['team']['gateway']['codex']
        assert not gateway['enabled'] and gateway['used'] == 0 and not gateway['pending']
        stage('setup')
        if scenario in SETUP:
            SETUP[scenario](pilot)
        before = pilot.status()
        stage('browser')
        browser(pilot, scenario, width)
        stage('postcheck')
        after = pilot.status()
        assert after['pid'] == pilot.p.pid and not after['busy']
        assert after['executor_seat']['state'] == 'free'
        assert after['team']['gateway']['codex'] == gateway
        assert all(not job['run'] and not job['attempt'] for job in after['items'])
        assert not any((pilot.path / 'runs').iterdir())

        if scenario == 'editor':
            assert not after['items']
            catalog = pilot.call('team', dict(area='workflow_query', body=dict(op='catalog')))['result']
            template, = catalog['templates']
            assert template['latest'] == 1 and not catalog['instances'] and not catalog['approvals']
            assert template['versions'][0]['definition'] == catalog['example']
        elif scenario == 'race':
            assert len(after['items']) == 1 and not after['team']['validation_gates']
        elif scenario == 'resource_need':
            remaining, = actions(pilot)
            assert remaining['job'] == 2 and remaining['after'] == [1]
            assert not after['team']['command_center']['answers']
        else:
            for key in ('items', 'revision', 'executor_seat'):
                assert before[key] == after[key]


def worker_main(executable, scenario, width):
    phase = 'init'

    def stage(next_phase):
        nonlocal phase
        phase = next_phase
        print(f'{MARKER} {phase}', flush=True)

    try:
        run_scenario(Path(executable), scenario, int(width), stage)
    except Exception as exc:
        print(f'{MARKER} {phase} {type(exc).__name__}', flush=True)
        return 1
    print(f'{MARKER} postcheck complete', flush=True)
    return 0


def stop_worker(process):
    if os.name == 'nt':
        if process.poll() is None:
            taskkill = Path(os.environ['SystemRoot']) / 'System32' / 'taskkill.exe'
            try:
                subprocess.run([str(taskkill), '/PID', str(process.pid), '/T', '/F'],
                               stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, timeout=10)
            except (OSError, subprocess.TimeoutExpired):
                pass
            finally:
                if process.poll() is None:
                    process.kill()
    else:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass


def worker_outcome(returncode, stdout, *, timed_out=False):
    phase, error = 'init', 'WorkerExit'
    complete = False
    stages = []
    if isinstance(stdout, bytes):
        stdout = stdout.decode('utf-8', errors='replace')
    for line in (stdout or '').splitlines():
        parts = line.split()
        if len(parts) not in (2, 3) or parts[0] != MARKER or parts[1] not in PHASES:
            continue
        _, *fields = parts
        phase = fields[0]
        if len(fields) == 1:
            stages.append(phase)
        elif fields == ['postcheck', 'complete']:
            complete = tuple(stages) == PHASES
        elif re.fullmatch(r'[A-Za-z][A-Za-z0-9_]{0,63}', fields[1]):
            error = fields[1]
    if timed_out:
        return Outcome(False, phase, 'TimeoutExpired')
    if returncode == 0 and complete and error == 'WorkerExit':
        return Outcome(True, 'postcheck')
    return Outcome(False, phase, error)


def launch_worker(executable, scenario, width):
    # Each worker owns its Pilot and browser. Report only typed stage markers
    # from its output, which can also contain local pairing details.
    worker = (
        'import runpy, sys; '
        'run = runpy.run_path(sys.argv[1])["worker_main"]; '
        'sys.exit(run(*sys.argv[2:]))'
    )
    with subprocess.Popen(
        [sys.executable, '-I', '-B', '-X', 'utf8', '-c', worker, str(Path(__file__).resolve()),
         str(executable), scenario, str(width)],
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        text=True, encoding='utf-8', errors='replace', start_new_session=os.name != 'nt',
    ) as process:
        try:
            stdout, _ = process.communicate(timeout=WORKER_LIMIT)
        except subprocess.TimeoutExpired as exc:
            stop_worker(process)
            return worker_outcome(None, exc.output, timed_out=True)
        return worker_outcome(process.returncode, stdout)


def worker_count(scenarios, jobs):
    capacity = max(1, (os.cpu_count() or 1) // 2) if jobs is None else jobs
    return min(len(scenarios), MAX_JOBS, capacity)


def run_selected(executable, scenarios, width, jobs, launch=None):
    launch = launch_worker if launch is None else launch
    lock = Lock()
    active = peak = 0

    def run(scenario):
        nonlocal active, peak
        started = monotonic()
        with lock:
            active += 1
            peak = max(peak, active)
        try:
            result = launch(executable, scenario, width)
        except Exception as exc:
            result = Outcome(False, 'init', type(exc).__name__)
        finally:
            with lock:
                active -= 1
        return replace(result, seconds=monotonic() - started)

    with ThreadPoolExecutor(max_workers=worker_count(scenarios, jobs)) as pool:
        outcomes = dict(zip(scenarios, pool.map(run, scenarios), strict=True))
    return outcomes, peak


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('host', type=Path, help='absolute path to a local prebuilt workflow.exe')
    parser.add_argument('--scenario', choices=SCENARIOS, action='append')
    parser.add_argument('--jobs', type=int, choices=range(1, MAX_JOBS + 1))
    parser.add_argument('--width', type=int, default=1280)
    args = parser.parse_args(argv)
    scenarios = args.scenario or SCENARIOS
    if not __debug__ or args.width < 1024 or len(scenarios) != len(set(scenarios)):
        parser.error('enable assertions, use width at least 1024 and select each scenario once')
    name = 'workflow.exe' if os.name == 'nt' else 'workflow'
    if not args.host.is_absolute() or args.host.drive.startswith('\\') or args.host.name != name:
        parser.error('specify an absolute local workflow.exe path')
    try:
        host = isolated(args.host)
        digest = binary(host, synthetic=False)
    except (InvalidInput, OSError):
        parser.error('use a local prebuilt host executable outside the formal runtime')

    outcomes, peak = run_selected(host, scenarios, args.width, args.jobs)
    for scenario, outcome in outcomes.items():
        detail = '' if outcome.passed else f' {outcome.phase} {outcome.error}'
        print(f'{"PASS" if outcome.passed else "FAIL"} {scenario} {outcome.seconds:.2f}s{detail}')
    print(f'Peak workers {peak}')
    try:
        unchanged = binary(host, synthetic=False) == digest
    except (InvalidInput, OSError):
        unchanged = False
    if not unchanged:
        print('FAIL host executable changed', file=sys.stderr)
    return int(not unchanged or not all(outcome.passed for outcome in outcomes.values()))


if __name__ == '__main__':
    sys.exit(main())
