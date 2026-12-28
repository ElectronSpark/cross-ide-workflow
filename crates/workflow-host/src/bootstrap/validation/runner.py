"""Embedded, fixed tool adapter. Rust owns the policy and issues one step at a time."""
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys


def require(value):
    if not value:
        raise ValueError('integrity')


def contain():
    # Join the adapter to a private kill-on-close job *before* launching children.
    # No process lookup by name or PID. Only this adapter holds the handle.
    from ctypes import wintypes as w

    class Limits(ctypes.Structure):
        _fields_ = [('process', ctypes.c_int64), ('job', ctypes.c_int64),
                    ('flags', w.DWORD), ('minimum', ctypes.c_size_t), ('maximum', ctypes.c_size_t),
                    ('active', w.DWORD), ('affinity', ctypes.c_size_t), ('priority', w.DWORD),
                    ('scheduling', w.DWORD)]

    class Extended(ctypes.Structure):
        _fields_ = [('limits', Limits), ('counters', ctypes.c_uint64 * 6),
                    ('memory', ctypes.c_size_t * 4)]

    api = ctypes.WinDLL('kernel32', use_last_error=True)

    def call(name, result, *args):
        func = getattr(api, name)
        func.argtypes = args
        func.restype = result
        return func

    job = call('CreateJobObjectW', w.HANDLE, w.LPVOID, w.LPCWSTR)(None, None)
    require(job)
    info = Extended()
    info.limits.flags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    require(call('SetInformationJobObject', w.BOOL, w.HANDLE, ctypes.c_int, w.LPVOID,
                 w.DWORD)(job, 9, ctypes.byref(info), ctypes.sizeof(info)))
    process = call('GetCurrentProcess', w.HANDLE)()
    require(call('AssignProcessToJobObject', w.BOOL, w.HANDLE, w.HANDLE)(job, process))


def digest(data):
    return hashlib.sha256(data).hexdigest()


def regular(path, directory=False):
    info = path.lstat()
    # Cloud files may be reparse points but must never redirect the path.
    require(not path.is_symlink() and not getattr(path, 'is_junction', lambda: False)())
    require(path.is_dir() if directory else path.is_file())


def source_file(base, name):
    path = base / name
    for parent in path.parents:
        if parent == base:
            break
        regular(parent, True)
    regular(path)
    require(path.resolve().is_relative_to(base.resolve()))
    return path.read_bytes()


def safe_name(name):
    for part in name.split('/'):
        require(part not in ('', '.', '..') and part.lower() not in ('.git', '.cargo'))
        require(not re.search(r'[\x00-\x1f<>:"\\|?*]|[ .]$', part))
        require(not re.match(r'^(?:con|prn|aux|nul|com\d|lpt\d)(?:\.|$)', part, re.I))


def fingerprint(entries):
    result = hashlib.sha256()
    for key in sorted(entries):
        result.update(key.encode('utf-8') + b'\0' + entries[key].encode('ascii'))
    return result.hexdigest()


def git(*args, data=b''):
    cmd = [tools['git'], '--no-optional-locks', '--no-replace-objects',
           '-c', 'core.fsmonitor=false', '-c', 'core.hooksPath=NUL',
           '-c', 'core.untrackedCache=false', '-c', 'core.pager=cat']
    return subprocess.run(cmd + list(args), cwd=root, env=env, input=data, check=True,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL).stdout


def snapshot(materialize):
    # Anchor at the exact repository. No parent discovery or implicit branch name.
    regular(root / '.git', True)
    require(git('rev-parse', '--show-prefix').strip() == b'')
    require(git('rev-parse', '--verify', 'HEAD').strip().decode() == commit)
    git('diff-index', '--quiet', '--cached', '--no-ext-diff', '--no-textconv', commit, '--')
    require(not git('ls-files', '--others', '--exclude-standard', '-z'))
    raw = git('ls-tree', '-rz', '--full-tree', commit)
    tree = digest(raw)
    require(not request['tree'] or tree == request['tree'])
    pending = []
    for line in raw.rstrip(b'\0').split(b'\0'):
        header, name = line.split(b'\t', 1)
        mode, kind, oid = header.split()
        require(mode in (b'100644', b'100755') and kind == b'blob')
        require(re.fullmatch(b'[0-9a-f]{40}', oid))
        name = name.decode('utf-8')
        safe_name(name)
        pending.append((name, oid))
    require(len(set(n.casefold() for n, _ in pending)) == len(pending))
    # --batch returns raw blobs, without filters, export substitutions or checkout EOL.
    from io import BytesIO
    stream = BytesIO(git('cat-file', '--batch', data=b''.join(o + b'\n' for _, o in pending)))
    original, content = {}, {}
    for name, oid in pending:
        found, kind, count = stream.readline().split()
        require(found == oid and kind == b'blob' and count.isdigit())
        blob = stream.read(int(count))
        require(len(blob) == int(count) and stream.read(1) == b'\n')
        current = source_file(root, name)
        require(current == blob or (b'\0' not in blob and current.replace(b'\r\n', b'\n') == blob))
        original[name], content[name] = digest(current), digest(blob)
        if materialize:
            dest = source / name
            dest.parent.mkdir(exist_ok=True, parents=True)
            with dest.open('xb') as file:
                file.write(blob)
    require(not stream.read(1))
    return dict(tree=tree, original=fingerprint(original), content=fingerprint(content),
                paths=sorted(content))


def inspect_copy():
    actual = {}
    for parent, dirs, files in os.walk(source, onerror=lambda _: require(False)):
        for name in dirs:
            regular(Path(parent) / name, True)
        for name in files:
            key = (Path(parent) / name).relative_to(source).as_posix()
            actual[key] = digest(source_file(source, key))
    return fingerprint(actual)


def dependencies():
    # Only the sparse index entries and checksum-bound archives used by this lock.
    # No inherited cargo config, shared target, credentials or credential helpers.
    import tomllib
    registry = Path(request['cache']) / 'registry'
    private = work / 'cargo' / 'registry'
    lock = tomllib.loads((source / 'Cargo.lock').read_text(encoding='utf-8'))
    for package in lock['package']:
        if 'source' not in package:
            continue
        require(package['source'] == 'registry+https://github.com/rust-lang/crates.io-index')
        name, version = package['name'], package['version']
        require(re.fullmatch('[A-Za-z0-9_-]+', name) and re.fullmatch('[A-Za-z0-9._+-]+', version))
        key = name.lower()
        prefix = (str(len(key)) if len(key) < 3 else '3/' + key[0] if len(key) == 3
                  else key[:2] + '/' + key[2:4])
        for index in (registry / 'index').glob('index.crates.io-*'):
            archive = Path('cache') / index.name / (name + '-' + version + '.crate')
            if not (registry / archive).is_file():
                continue
            for item in [archive, Path('index') / index.name / 'config.json',
                         Path('index') / index.name / '.cache' / prefix / key]:
                data = source_file(registry, item)
                if item == archive:
                    require(digest(data) == package['checksum'])
                dest = private / item
                dest.parent.mkdir(exist_ok=True, parents=True)
                dest.write_bytes(data)
            break
        else:
            # A locked package may only be built on a different target platform.
            for index in (registry / 'index').glob('index.crates.io-*'):
                entry = Path('index') / index.name / '.cache' / prefix / key
                if (registry / entry).is_file():
                    dest = private / entry
                    dest.parent.mkdir(exist_ok=True, parents=True)
                    dest.write_bytes(source_file(registry, entry))
                    break


def cargo():
    common = ['--locked', '--offline']
    commands = {
        'format': ['fmt', '--all', '--', '--check'],
        'test': ['test', '--workspace', '--all-targets', '--no-fail-fast', *common],
        'clippy': ['clippy', '--workspace', '--all-targets', *common, '--', '-D', 'warnings'],
        'build': ['build', '--package', 'workflow-host', '--bin', 'workflow', *common],
    }
    result = subprocess.run([tools['cargo'], *commands[step]], cwd=source, env=env,
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    stdout = result.stdout.replace(b'\r\n', b'\n')
    output = digest(result.stdout + b'\0' + result.stderr)
    if step == 'build' and not result.returncode:
        output = digest(program.read_bytes())
    verdicts = re.findall(rb'^test ([^ ]+) \.\.\. (ok|FAILED)$', stdout, re.MULTILINE)
    tests = [m.decode('ascii', 'replace') for m, _ in verdicts]
    cases = [[m.decode('ascii'), verdict == b'ok'] for m, verdict in verdicts if m.isascii()]
    return dict(code=result.returncode, output=output, tests=tests,
                cases=cases,
                failed=bool(re.search(rb'^test result: FAILED\. \d+ passed; [1-9]\d* failed;', stdout, re.M)))


def gui():
    # Chrome resolves its default profile through the Windows Known Folder API.
    # Give the temporary user its own valid profile tree, separate from Playwright.
    for key, name in [('LOCALAPPDATA', 'Local'), ('APPDATA', 'Roaming')]:
        folder = work / 'AppData' / name
        folder.mkdir(parents=True, exist_ok=True)
        env[key] = str(folder)
    script = request['gui']
    args = [tools['node'], '-e', script, tools['node_path'], tools['chrome']]
    options = dict(cwd=work, env=env, stderr=subprocess.DEVNULL, stdout=subprocess.PIPE)
    if request['synthetic']:
        page = source / 'crates/workflow-host/src/office.html'
        result = subprocess.run([*args, 'synthetic'], input=page.read_bytes(), check=True, **options)
        require(result.stdout.strip() == b'synthetic')
        return dict(output=digest(result.stdout))
    from http.client import HTTPConnection
    import socket
    import time
    import uuid
    require(digest(program.read_bytes()) == request['build'])
    home = work / 'pilot'
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    require(port > 1024 and port != 17836)
    subprocess.run([program, 'init', home, 'pilot', source, commit, str(port), program],
                   check=True, stdin=subprocess.DEVNULL, **options)
    config = json.loads((home / 'config.json').read_text(encoding='utf-8'))
    require(config['mode'] == 'pilot' and config['port'] == port and config['baseline'] == commit)

    def call(route, body=None):
        connection = HTTPConnection('127.0.0.1', port, timeout=5)
        headers = {'Origin': 'http://127.0.0.1:' + str(port), 'Content-Type': 'application/json',
                   'X-Workflow-Access': config['access'], 'X-Workflow-Token': token}
        try:
            connection.request('POST' if body is not None else 'GET', '/api/' + route,
                               json.dumps(body) if body is not None else None, headers)
            reply = connection.getresponse()
            require(reply.status == 200)
            return json.load(reply)
        finally:
            connection.close()

    service = subprocess.Popen([program, 'serve', home], stdin=subprocess.DEVNULL, **options)
    try:
        token = ''
        while service.poll() is None:
            try:
                status = call('status')
                break
            except ConnectionRefusedError:
                time.sleep(.1)
        else:
            raise RuntimeError()
        require(status['mode'] == 'pilot' and not status['items'])
        token = status['token']
        with subprocess.Popen([*args, str(port)], stdin=subprocess.DEVNULL, **options) as browser:
            code = browser.stdout.readline().strip().decode('ascii')
            require(re.fullmatch('[0-9a-f]{20}', code))
            call('approve-browser', {'code': code})
            output = browser.stdout.read()
            require(browser.wait() == 0 and output.strip() == b'pilot')
        require(not call('status')['items'] and not list((home / 'runs').iterdir()))
        call('command', {'op': 'stop', 'request': str(uuid.uuid4())})
        require(service.wait(30) == 0)
        return dict(output=digest(output))
    finally:
        if service.poll() is None:
            service.kill()
            service.wait()


def main():
    if step == 'attributes':
        import stat
        require(work.name == 'work' and work.parent.name.startswith('km-valid-'))
        require((work.parent / 'owner.sha256').is_file())
        for parent, folders, files in os.walk(work, onerror=lambda _: require(False)):
            # Skip Windows cache junctions before descent. Do not follow or chmod links.
            folders[:] = [name for name in folders if not
                          (Path(parent, name).lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT)]
            for name in folders:
                regular(Path(parent) / name, True)
            for name in files:
                path = Path(parent) / name
                info = path.lstat()
                if (stat.S_ISREG(info.st_mode) and info.st_nlink == 1
                        and not info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
                        and info.st_file_attributes & stat.FILE_ATTRIBUTE_READONLY):
                    require(path.resolve().is_relative_to(work.resolve()))
                    path.chmod(stat.S_IWRITE)
        return {}
    if step in ('prepare', 'verify', 'boundary', 'scope'):
        summary = snapshot(step == 'scope')
        if step == 'scope':
            require(inspect_copy() == summary['content'])
            dependencies()
        return summary
    if step == 'diff':
        return dict(content=inspect_copy())
    if step == 'gui':
        return gui()
    return cargo()


if __name__ == '__main__':
    try:
        contain()
        request = json.load(sys.stdin.buffer)
        step, tools = request['step'], request['tools']
        root, commit = Path(request['root']), request['commit']
        env = os.environ.copy()
        if request['work']:
            work = Path(request['work'])
            source = work / 'source'
            program = work / 'target/debug/workflow.exe'
        result = main()
        sys.stdout.buffer.write(json.dumps(result, ensure_ascii=True).encode('ascii'))
    except Exception:
        sys.exit(1)
