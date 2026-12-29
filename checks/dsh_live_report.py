"""Read one KMOrchestrator selfhost status or replay its audit projection offline.

Only numeric identities and normalized categories/times reach the two tools.
Launch share uses known executors on started first work, not eligibility,
provider acceptance, time spent, or billing. No raw snapshot is saved.
"""
import argparse
from collections import Counter, defaultdict
from http.client import HTTPException
import json
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from rolling_collect import Blocked, snapshot
from rolling_delivery import load


# Keep in sync with bootstrap/deepseek.rs Cause. Never echo unrecognized text.
PREFLIGHT = {'setup', 'spawn', 'preflight_expired', 'preflight_sign_in',
             'preflight_model', 'preflight_rejected'}
CAUSES = PREFLIGHT | {
    'pipe', 'worker_exit', 'no_reply', 'protocol', 'timeout', 'runtime',
    'stream_expired', 'stream_denied', 'rate_limited', 'token_limit', 'text_limit',
    'invalid_text', 'invalid_usage', 'missing_usage', 'missing_request_id',
    'unexpected_event', 'stream_order', 'truncated_stream', 'finish_rejected',
    'stream_error', 'invalid_handoff', 'handoff_write',
}


def maker_fault(rows):
    """Allowlist only bound audit annotations, never infer a cause from elapsed time."""
    seen = None
    for row in rows:
        facts = row['facts']
        receipt = row['event'] == 'receipt'
        provider = facts.get('provider')
        nested = isinstance(provider, dict) and 'maker_fault' in provider
        direct = 'maker_fault' in facts
        if not direct and not nested:
            continue
        # A valid escalation can be blocked *after* generation. A preflight
        # failure instead has no payload, usage, or successful transport.
        if receipt:
            if (direct or set(provider) != {'maker_fault'}
                    or facts.get('valid') is not False or facts.get('transport_ok') is not False
                    or facts.get('next_state') != 'blocked' or facts.get('meter') is not None
                    or facts.get('session_sha256') is not None):
                return {'status': 'invalid'}
        elif (nested or row['event'] not in ('uncertain', 'cost_pending')
              or facts.get('present') is not False or facts.get('result_sha256') is not None):
            return {'status': 'invalid'}
        note = (provider if receipt else facts)['maker_fault']
        expected = 'not_started' if receipt else 'unconfirmed'
        if (not isinstance(note, dict)
                or set(note) != {'cause', 'generation', 'diagnostic_sha256'}
                or not isinstance(note['cause'], str) or note['cause'] not in CAUSES
                or note['generation'] != expected
                or not isinstance(note['diagnostic_sha256'], str)
                or not re.fullmatch('[0-9a-f]{64}', note['diagnostic_sha256'])
                or (receipt and note['cause'] not in PREFLIGHT)
                or (seen is not None and seen != note)):
            return {'status': 'invalid'}
        seen = note
    if seen is None:
        return None
    return dict(cause=seen['cause'], generation=seen['generation'])


def integer(value, minimum=1):
    return type(value) is int and value >= minimum


def group_runs(operations):
    """Collapse only identical replayed audit IDs. Never merge two runs."""
    if not isinstance(operations, list):
        raise ValueError('missing operations')
    seen, groups = {}, defaultdict(list)
    replays = 0
    for row in operations:
        if not isinstance(row, dict) or not integer(row.get('id')) or not integer(row.get('run')):
            raise ValueError('invalid audit identity')
        key = row['id']
        encoded = json.dumps(row, sort_keys=True, allow_nan=False)
        if key in seen:
            if seen[key] != encoded:
                raise ValueError('conflicting audit identity')
            replays += 1
            continue
        seen[key] = encoded
        groups[row['run']].append(row)
    return groups, replays


def check_hold(rows):
    """Mirror engine/recovery::detach, not the later business state of the job."""
    if [r['event'] for r in rows] != ['reserved', 'launched', 'uncertain', 'cost_pending']:
        raise ValueError('unbound charge hold')
    reserve, launch, observed, hold = (r['facts'] for r in rows)
    until = hold.get('observed_until')
    if (reserve.get('executor') != 'deepseek-harness' or not integer(rows[0]['permit'])
            or observed.get('same_epoch') is not True
            or not integer(hold.get('actor')) or hold['actor'] != 1
            or hold.get('process_exited') is not True or not integer(until)
            or not rows[2]['time'] <= until <= rows[3]['time']
            or hold.get('provider') != {'model': 'deepseek-v4-pro',
                                        'provider': 'deepseek-account', 'charge': 'pending'}):
        raise ValueError('unconfirmed charge hold')
    if (not isinstance(reserve['epoch'], str) or not reserve['epoch']
            or not integer(reserve['fence'])
            or not re.fullmatch('[0-9a-f]{64}', reserve['input_sha256'])
            or not re.fullmatch('[0-9a-f]{64}', launch['started_sha256'])):
        raise ValueError('missing charge binding')
    for f in (observed, hold):
        # Matching values and types are checked in classify. Here all four
        # binding fields must exist, even though older ordinary receipts omit some.
        if (not {'epoch', 'fence', 'input_sha256', 'started_sha256'} <= f.keys()
                or f.get('owns_ticket') is not True or f.get('input_matches') is not True
                or f.get('marker') is not True or f.get('legacy') is not False
                or f.get('present') is not False or f['result_sha256'] is not None):
            raise ValueError('incomplete missing-result evidence')


def classify(rows, diagnose):
    """Keep dispatch, wrapper start, transport and outcome separate."""
    start = rows[0]
    fields = ('job', 'group', 'phase', 'attempt', 'permit')
    for r in rows:
        if (not all(integer(r[k]) for k in ('job', 'group', 'attempt'))
                or r['phase'] not in ('work', 'check', 'review')
                or (r['permit'] is not None and not integer(r['permit']))
                or not all(r[k] == start[k] for k in fields)
                or not integer(r['time'], 0) or not isinstance(r['facts'], dict)):
            raise ValueError('inconsistent operation')
    if any(a['id'] >= b['id'] or a['time'] > b['time'] for a, b in zip(rows, rows[1:])):
        raise ValueError('unordered operation')
    facts = start['facts']
    executor = facts.get('executor')
    selection = facts.get('selection')
    if selection is not None and (not isinstance(selection, dict)
                                  or selection.get('executor') != executor):
        raise ValueError('conflicting selection')
    engine = {'deepseek-harness': 'deepseek', 'codex': 'codex', None: 'unknown'}[executor]
    run, phase = start['run'], start['phase']
    if engine == 'deepseek' and (phase != 'work' or start['attempt'] != 1
                                 or start['group'] != start['job']
                                 or (selection or {}).get('model') not in (None, 'deepseek-v4-pro')):
        raise ValueError('invalid DeepSeek role')
    if start['event'] != 'reserved':
        raise ValueError('missing reservation')
    if len(rows) == 1:
        return None
    if rows[1]['event'] != 'launched' or rows[1]['facts'].get('wrapper') is not True:
        raise ValueError('missing launch')
    # Acceptance refers to the review and is not another model result.
    if rows[-1]['event'] == 'accepted':
        if (phase != 'review' or rows[-2]['event'] != 'receipt'
                or rows[-2]['facts'].get('next_state') != 'acceptance'):
            raise ValueError('orphan acceptance')
        rows = rows[:-1]
    events = []
    success = ('queued', 'acceptance', 'returned') if phase == 'review' else ('queued',)
    for row in rows:
        event, f = row['event'], row['facts']
        if event == 'receipt':
            if (f.get('next_state') == 'blocked' and type(f.get('valid')) is bool
                    and type(f.get('transport_ok')) is bool
                    and (not f['valid'] or (phase == 'work' and f['transport_ok']))):
                event = 'blocked'
            elif (f.get('valid') is True and f.get('transport_ok') is True
                  and f.get('next_state') in success):
                event = 'received'
            else:
                raise ValueError('invalid receipt')
        elif event == 'cost_pending':
            check_hold(rows)
        elif event not in ('reserved', 'launched', 'uncertain'):
            raise ValueError('unsupported lifecycle')
        for key, source in [('input_sha256', facts), ('started_sha256', rows[1]['facts']),
                            ('epoch', facts), ('fence', facts)]:
            if key in f and key in source and (type(f[key]) is not type(source[key])
                                               or f[key] != source[key]
                                               or (key == 'fence' and not integer(f[key]))):
                raise ValueError('operation binding changed')
        events.append((run, event, row['time']))
    outcome, elapsed, pending = diagnose(events)
    launch = (start['job'], run, phase, start['attempt'], engine)
    return launch, dict(job=start['job'], run=run, phase=phase, attempt=start['attempt'],
                        outcome=outcome, launch_to_outcome_s=elapsed, uncertain_to_hold_s=pending,
                        maker_fault=maker_fault(rows) if engine == 'deepseek' else None)


def report(state, summarize, diagnose):
    team = state['team']
    audit = team['command_center']['audit']
    if (not integer(team['version'], 0) or audit['ok'] is not True
            or not isinstance(audit['legacy'], list)):
        raise ValueError('unverified audit')
    groups, replays = group_runs(audit['operations'])
    observed, excluded, waiting = {}, {}, []
    first = defaultdict(set)
    for run, rows in groups.items():
        # If two runs claim the same first work, a malformed receipt on one
        # does not establish the other as the unique original.
        for r in rows:
            if (r.get('event') == 'launched' and r.get('phase') == 'work'
                    and integer(r.get('job')) and integer(r.get('attempt')) and r['attempt'] == 1):
                first[r['job']].add(run)
        try:
            record = classify(rows, diagnose)
        except (KeyError, ValueError, TypeError):
            excluded[run] = 'inconsistent_or_unsupported'
            continue
        if record is None:
            waiting.append(run)
            continue
        observed[run] = record
    for runs in first.values():
        if len(runs) > 1:
            for run in runs:
                excluded[run] = 'conflicting_first_work'
                observed.pop(run, None)
    launches = [launch for launch, _ in observed.values()]
    deepseek, codex, unknown, share = summarize(launches)
    outcomes = [out for launch, out in observed.values() if launch[-1] == 'deepseek']
    return dict(revision=team['version'], legacy_items=len(audit['legacy']),
                replayed_events=replays, reserved_only=sorted(waiting),
                excluded=[dict(run=r, reason=excluded[r]) for r in sorted(excluded)],
                launches_by_phase=dict(Counter(row[2] for row in launches)),
                first_work=dict(deepseek=deepseek, codex=codex, unknown=unknown,
                                known_started=deepseek + codex, deepseek_basis_points=share,
                                basis='known executor on launched first work, not eligibility'),
                deepseek_outcomes=dict(Counter(r['outcome'] for r in outcomes)),
                deepseek_runs=outcomes)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    src = parser.add_mutually_exclusive_group(required=True)
    src.add_argument('--home', type=Path, help='read one local selfhost GET /api/status')
    src.add_argument('--snapshot', type=Path, help='offline status projection with team and audit')
    parser.add_argument('--project', type=Path, default=Path.cwd())
    args = parser.parse_args(argv)
    try:
        from dsh_first_pass import summarize
        from dsh_outcome import diagnose
        state = (load(args.snapshot) if args.snapshot else
                 snapshot(args.home, args.project.resolve(strict=True)))
        result = report(state, summarize, diagnose)
    except (Blocked, HTTPException, OSError, ValueError, KeyError, TypeError, ImportError,
            RecursionError, AttributeError):
        print('Unavailable or inconsistent audit, inputs or local tools.', file=sys.stderr)
        return 2
    print(json.dumps(result, sort_keys=True))
    return 3 if result['excluded'] else 0


if __name__ == '__main__':
    sys.exit(main())
