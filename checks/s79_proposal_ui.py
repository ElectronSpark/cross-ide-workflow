"""Verify that GUI suggestions, preview, cancellation and freeze have no dispatch effect."""
from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s79_browser import browser
from s79_proposal import setup, catalog
from s79_validation import validation_trial
from s7_native import calls


if __name__ == '__main__':
    exe, fixture, tools = [Path(v).resolve(strict=True) for v in sys.argv[1:]]
    for width in (1280, 360):
        with validation_trial(exe, fixture, tools) as p:
            setup(p)
            browser(p, 'proposal', width)
            row, = catalog(p)['plans']
            assert row['active'] and not row['observations'] and not calls(p)
            assert row['cost'] == row['budget'] == 3 and len(row['fixed']) == 9
    print('PASS only frozen proposal, fixed workflow preserved, no dispatch')
