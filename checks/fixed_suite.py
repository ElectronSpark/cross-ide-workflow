"""Offline project suite for reviewed KMOrchestrator commits. Run from the checkout."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import traceback


# batch_git may pin this file outside the worktree. Always use the tested checkout.
sys.dont_write_bytecode = True
sys.path.insert(0, str(Path('checks').resolve()))
try:
    from s713_backend import binary, digest_matches, isolated
except ImportError:
    traceback.print_exc()
    raise SystemExit(2)


# Python normally returns 1 for both failed assertions and environment errors.
# Keep the original traceback and distinguish them inside the isolated process.
PILOT = """
import runpy, sys, traceback
sys.argv.pop(0)
try:
    runpy.run_path(sys.argv[0], run_name='__main__')
except AssertionError as exc:
    traceback.print_exc()
    sys.exit(10 if exc.__context__ is None else 2)
except SystemExit as exc:
    if exc.code == 10:
        print('Pilot exited 10 without an assertion', file=sys.stderr)
        sys.exit(2)
    raise
"""
PYTHON = (sys.executable, '-I', '-B', '-X', 'utf8', '-c', PILOT)


def run(*args):
    proc = subprocess.run(args, stdin=subprocess.DEVNULL)
    if proc.returncode:
        if args[0] in ('cargo', 'rustc'):
            raise SystemExit(10 if proc.returncode in (1, 101) else 2)
        raise SystemExit(10 if args[:len(PYTHON)] == PYTHON and proc.returncode == 10 else 2)


def check_cargo():
    # Cargo reports missing tools and uncached dependencies with the same
    # statuses as some build failures. Keep these probes outside run().
    version = subprocess.run(['rustc', '-vV'], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True)
    host = next((line[6:].strip() for line in version.stdout.splitlines() if line.startswith('host: ')), '')
    if version.returncode or not host:
        print('Could not determine the native Rust target', file=sys.stderr)
        raise SystemExit(2)
    for command in (
        ('cargo', 'fmt', '--version'),
        ('cargo', 'clippy', '--version'),
        ('cargo', 'metadata', '--locked', '--offline', '--format-version', '1', '--filter-platform', host),
    ):
        if subprocess.run(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL).returncode:
            print('Preflight failed:', *command, file=sys.stderr)
            raise SystemExit(2)


def check_gui():
    # Resolve from the same directory as the UI scripts. Never install a browser.
    probe = """
    require('playwright').chromium.launch({
      channel:'chrome', headless:true, chromiumSandbox:true,
      args:['--disable-background-networking','--no-proxy-server','--host-resolver-rules=MAP * ~NOTFOUND']
    }).then(browser => browser.close()).catch(error => { console.error(error.message); process.exitCode=1; });
    """
    if not shutil.which('node') or subprocess.run(
            ['node', '-e', probe], cwd='checks', stdin=subprocess.DEVNULL).returncode:
        print('--gui requires Node, Playwright and a working local Chrome', file=sys.stderr)
        raise SystemExit(2)


def run_pilots(host, fixture, gui=False):
    import agent_host_sessions
    if not Path('checks/coord_close_race.py').is_file():
        print('Missing Sprint close race Pilot in the tested checkout', file=sys.stderr)
        raise SystemExit(2)
    if not all(callable(getattr(agent_host_sessions, name, None)) for name in ('pending_charge', 'same_case')):
        print('Missing cost or escalation Pilot in the tested checkout', file=sys.stderr)
        raise SystemExit(2)
    coordinator = host.with_name('workflow-coordinate' + host.suffix)
    programs = dict(host=host, fixture=fixture, coordinator=coordinator,
                    batch=host.with_name('workflow-batch' + host.suffix))
    pinned = {key: binary(isolated(path), synthetic=key == 'fixture') for key, path in programs.items()}
    print('Pilot SHA-256', pinned, flush=True)
    run(*PYTHON, 'checks/s4_web.py', host)
    run(*PYTHON, 'checks/smoke.py', host, fixture, *(['--gui'] if gui else []))
    run(*PYTHON, 'checks/coord_pilot.py', host, fixture, coordinator)
    run(*PYTHON, 'checks/resident_pilot.py', host, fixture, coordinator)
    run(*PYTHON, 'checks/coord_close_race.py', host, fixture, coordinator)
    # Includes the full cost_pending.scenario with this build's fixture.
    run(*PYTHON, 'checks/agent_host_sessions.py', host, fixture, *(['--browser'] if gui else []))
    if gui:
        run(*PYTHON, 'checks/agent_sessions.py', host)  # Includes api_trial.
        run(*PYTHON, 'checks/overview_pilot.py', host)
        run('node', 'checks/desktop_nav_ui.cjs', host)
        run(*PYTHON, 'checks/desktop_parallel.py', host)
    else:
        import agent_sessions
        with agent_sessions.trial(host) as pilot:
            agent_sessions.api_trial(pilot)
        print('PASS isolated agent API', flush=True)
    if not digest_matches(programs, pinned, programs):
        print('Pilot executables changed during the suite', file=sys.stderr)
        raise SystemExit(2)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('--gui', action='store_true', help='also require local Chrome and Playwright checks')
    args = parser.parse_args(argv)
    tools = ('git', 'rustc', 'cargo')
    if not __debug__ or not all(shutil.which(t) for t in tools) or not Path('Cargo.lock').is_file():
        parser.error('enable assertions and run from the checkout with Git, rustc and Cargo')
    try:
        execute(args.gui)
    except AssertionError as error:
        traceback.print_exc()
        raise SystemExit(10 if error.__context__ is None else 2)
    except Exception:
        traceback.print_exc()
        raise SystemExit(2)


def execute(gui):
    if not Path('checks/s7_fixture.rs').is_file():
        raise FileNotFoundError('missing synthetic checks/s7_fixture.rs')
    temp = isolated(Path(tempfile.gettempdir()).resolve())
    if temp.is_relative_to(Path.cwd().resolve()):
        raise ValueError('use a temporary directory outside the checkout')
    os.environ.update(CARGO_NET_OFFLINE='true', CARGO_BUILD_JOBS='2', RUST_TEST_THREADS='2',
                      CARGO_PROFILE_TEST_DEBUG='0', CARGO_PROFILE_DEV_DEBUG='0', PYTHONDONTWRITEBYTECODE='1')
    for name in ('WORKFLOW_UI_SHOTS', 'WORKFLOW_PORT', 'WORKFLOW_SEAT', 'WORKFLOW_S7_TEST_ROOT'):
        os.environ.pop(name, None)
    if gui:
        check_gui()
    with tempfile.TemporaryDirectory(prefix='batch-build-') as tmp:
        build = Path(tmp).resolve()
        suffix = '.exe' if os.name == 'nt' else ''
        os.environ['CARGO_TARGET_DIR'] = str(build)
        check_cargo()
        run('cargo', 'fmt', '--all', '--', '--check')
        run('cargo', 'clippy', '--locked', '--offline', '--workspace', '--all-targets', '--', '-D', 'warnings')
        run('cargo', 'test', '--locked', '--offline', '--workspace', '--all-targets')
        run('cargo', 'build', '--locked', '--offline', '-p', 'workflow-host',
            '--bin', 'workflow', '--bin', 'workflow-batch', '--bin', 'workflow-coordinate')
        fixture = build / ('s7_fixture' + suffix)
        run('rustc', '--edition', '2024', 'checks/s7_fixture.rs', '-o', fixture)
        host = build / 'debug' / ('workflow' + suffix)
        run_pilots(host, fixture, gui)


if __name__ == '__main__':
    main()
