"""Offline project suite for reviewed KMOrchestrator commits. Run from the checkout."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def run(*args):
    proc=subprocess.run(args,stdin=subprocess.DEVNULL)
    if proc.returncode:
        # An invocation error is not a product regression.
        raise SystemExit(10 if proc.returncode in (1,101) else 2)


def main():
    if not all(shutil.which(t) for t in ('git','rustc','cargo')) or not Path('Cargo.lock').is_file():
        raise SystemExit(2)
    os.environ.update(CARGO_NET_OFFLINE='true',CARGO_BUILD_JOBS='2',RUST_TEST_THREADS='2',
                      CARGO_PROFILE_TEST_DEBUG='0',CARGO_PROFILE_DEV_DEBUG='0',PYTHONDONTWRITEBYTECODE='1')
    with tempfile.TemporaryDirectory(prefix='batch-build-') as tmp:
        build=Path(tmp).resolve()
        suffix='.exe' if os.name=='nt' else ''
        os.environ['CARGO_TARGET_DIR']=str(build)
        run('cargo','fmt','--all','--','--check')
        run('cargo','clippy','--locked','--offline','--workspace','--all-targets','--','-D','warnings')
        run('cargo','test','--locked','--offline','--workspace','--all-targets')
        run('cargo','build','--locked','--offline','-p','workflow-host','--bin','workflow','--bin','workflow-batch')
        fixture=build/('s7_fixture'+suffix)
        run('rustc','--edition','2024','checks/s7_fixture.rs','-o',fixture)
        host=build/'debug'/('workflow'+suffix)
        run(sys.executable,'-I','-B','-X','utf8','checks/s4_web.py',host)
        run(sys.executable,'-I','-B','-X','utf8','checks/smoke.py',host,fixture)


if __name__=='__main__':
    main()
