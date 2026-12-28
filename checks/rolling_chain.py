"""Read one selfhost snapshot, attest accepted rolling tickets in a new private file.

python -I -B checks/rolling_chain.py --home LIVE --project . --first SCOPE1.json
[--next SCOPE2.json] [--preflight-97] --out OUT. Scope files follow rolling_collect / rolling_window.
0 = accepted_all for supplied tickets at this snapshot epoch, 3 = pending, 2 = conflict.
Historical operations use their own grant epochs. Check order.accepted_before_next
and order.intervening_reservations separately. A zero exit does not certify
uninterrupted handoff, complete target coverage, tests, integration or release.
"""
import argparse
from http.client import HTTPException
import json
import os
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rolling_collect as c
from rolling_collect import need, positive, sha
from rolling_window import ticket


def one(rows, number):
    matches = [r for r in rows if r['id'] == number]
    need(positive(number) and len(matches) == 1, 'missing or ambiguous original')
    return matches[0]


def authorize(center, start, result):
    """Use the grant at reservation, including its own historical epoch."""
    p = one(center['permits'], start['permit'])
    job, phase, n = start['job'], start['phase'], start['attempt']
    facts = start['facts']
    pick = facts['selection']
    ds = phase == 'work' and n == 1
    model = ('deepseek-v4-pro' if ds else 'gpt-6.2-sol') if phase == 'work' else 'gpt-6.3-astra'
    endpoint = 'deepseek-harness' if ds else 'codex'
    need(facts['executor'] == pick['executor'] == endpoint and pick['model'] == model
         and pick['tier'] == 'standard' and pick['fallback'] is False
         and facts['role_policy'] == 2, 'unexpected stage selection')
    need(p['op'] == 'activate' and p['actor'] == 1 and p['groups'] == [job]
         and p['pending'] is None and p['overlap'] is False
         and p['epoch'] == facts['epoch'] and p['time'] <= start['time'] < p['until']
         and p['retry'] == 0 and p['route'] is None and len(p['answers']) == 1,
         'invalid historical permit')
    a = one(center['answers'], p['answers'][0])
    req = one(center['requests'], a['request'])
    grant = p['models']
    need(a['choice'] == 'approve' and a['actor'] == 1 and a['role_policy'] == 2
         and a['group'] == req['group'] == req['job'] == job and req['kind'] == 'dispatch'
         and a['key'] == req['key'] and a['version'] == req['version']
         and p['version'] == req['version'] + 1 and req['affected'] == [job]
         and a['epoch'] == p['epoch'] and a['time'] <= p['time']
         and sum(a['id'] in row['answers'] for row in center['permits']
                 if row['op'] == 'activate') == 1
         and a['limit'] >= p['limit'] and a['until'] >= p['until']
         and a['models'] == grant and a['route'] is None, 'approval mismatch')
    starts = [r for r in center['audit']['operations']
              if r['permit'] == p['id'] and r['event'] == 'reserved']
    first, index = starts[0], starts.index(start) + 1
    previous = [r for r in center['audit']['operations']
                if r['job'] == job and r['id'] < first['id'] and r['event'] == 'receipt']
    need(req['phase'] == first['phase'] and req['attempt'] == first['attempt'] - int(req['phase'] == 'work')
         and req['run'] == (previous[-1]['run'] if previous else 0)
         and all(r['job'] == job for r in starts) and len(starts) <= p['limit']
         and facts['used'] == p['used'] + index and facts['remaining'] == p['limit'] - index,
         'permit consumption mismatch')
    if grant is not None:
        roles = a['model_binding']['role_bindings']
        role = ('make' if n == 1 else 'revise') if phase == 'work' else phase
        need(grant['job'] == job and grant['complexity'] == 'simple' and grant['paid_calls'] == 1
             and grant['version'] == facts['policy_version'] and grant == a['model_binding']['grant']
             and roles[role] == pick and (n == 1 or n == 2 and grant['allow_revision'] is True)
             and p['limit'] == (6 if grant['allow_revision'] else 3)
             and re.fullmatch('[0-9a-f]{64}', grant['runtime_sha256']), 'model grant mismatch')
    else:
        need(not ds and facts['policy_version'] is None, 'missing maker authorization')
    reported = (result.get('meter') or {}).get('reported_model')
    provider = result.get('provider') or {}
    need(reported in (None, model) and provider.get('model') in (None, model)
         and re.fullmatch('[a-f0-9]{64}', result['result_sha256']), 'conflicting model or receipt')
    if ds:
        need(provider.get('model') == model and provider['provider'] == 'deepseek-account'
             and provider['disconnected'] is False, 'unconfirmed Harness receipt')
    return dict(run=start['run'], permit=p['id'], answer=a['id'], request=req['id'],
                executor=endpoint, model=model, tier='standard', epoch_sha256=sha(p['epoch']),
                model_evidence='provider' if ds else 'meter' if reported else 'launch_selection',
                reserved_id=start['id'], result_sha256=result['result_sha256'])


def prior_return(job, rows, prior):
    """A RETURN clears the receipt binding. Check the check receipt and review start instead."""
    check, start, launched, review = rows[5:9]
    binding = check['facts']['binding']
    n, run = prior['attempt'], rows[0]['run']
    old = dict(job, **prior, binding=binding)
    c.receipt(old, rows, 'work', prior['candidate'], prior['author'])
    c.receipt(old, rows, 'check', 'CLEAN', prior['reviewer'])
    c.launch(old, rows, 'review', start['run'])
    origin, result = start['facts'], review['facts']
    status, _, reason = prior['review'].partition('\n')
    sealed = sha(f"office/{job['id']}/{run}/candidate\n{prior['candidate']}")
    need(status.strip() == 'RETURN' and reason.strip() and reason.strip() == prior['reason']
         and binding['task'] == job['task'] and binding['revision'] == n
         and binding['reviewer'] == binding['context'] == check['run'] + 1000
         and binding['seat'] == 'Blind' and positive(binding['branch'])
         and binding['digest'] == list(bytes.fromhex(sealed)) and origin['binding'] == binding
         and result['binding'] is None and result['next_state'] in ('queued', 'returned')
         and origin['session_sha256'] == result['session_sha256'] == sha(prior['reviewer'].lower())
         and result['valid'] is True and result['transport_ok'] is True
         and result['digest'] == sha(prior['review'])
         and result['started_sha256'] == launched['facts']['started_sha256']
         and all(origin[k] == result[k] for k in ('epoch', 'fence', 'input_sha256')),
         'unproven prior return')


def verify_job(state, spec, commit):
    center = state['team']['command_center']
    ops = center['audit']['operations']
    job = ticket(state, spec)
    rows = [r for r in ops if r['job'] == job['id']]
    done = job['state'] == 'done'
    need(job['group'] == job['id']
         and all(type(job[k]) is int and job[k] >= 0 for k in ('task', 'run', 'attempt'))
         and re.fullmatch('[a-z_]{1,32}', job['state']) and job['phase'] in ('work', 'check', 'review')
         and sum(r['event'] == 'accepted' for r in rows) == int(done), 'state or acceptance mismatch')
    result = dict(ticket=job['id'], state=job['state'], phase=job['phase'], run=job['run'],
                  attempt=job['attempt'], accepted=None, history=[], scope_commit=commit,
                  fingerprint=spec['fingerprint'])
    if job['task'] == 0:
        # engine::lease assigns the task during the first work reservation.
        need(job['state'] == 'queued' and job['phase'] == 'work' and job['attempt'] == job['run'] == 0
             and job['prior'] == [] and job['checks'] == 0 and not rows
             and all(job[k] == '' for k in ('author', 'reviewer', 'candidate', 'review'))
             and all(job.get(k) is None for k in ('binding', 'maker', 'selection')),
             'inconsistent unassigned ticket')
        result['pending'] = 'first reservation'
        return result
    if not done and job['state'] != 'acceptance':
        result['pending'] = 'independent PASS and acceptance'
        result['unverified_event_ids'] = [r['id'] for r in rows]
        return result
    _, proof = c.extract(job, ops, spec, commit)
    n = job['attempt']
    need(n == job['binding']['revision'] == len(job['prior']) + 1 == job['checks'] + 1
         and len(rows) == 9*n + int(done)
         and all(a['id'] < b['id'] and a['time'] <= b['time'] for a, b in zip(rows, rows[1:])),
         'unknown attempts, reordered or extra events')
    last = 0
    for i, original in enumerate([*job['prior'], job], 1):
        group = rows[9*i-9:9*i]
        reviewer = original['reviewer'].lower()
        need(original['attempt'] == i and original['author'].lower() != reviewer and sum(
            v.get(field, '').lower() == reviewer for item in state['items']
            for v in [item, *item['prior']] for field in ('author', 'reviewer')) == 1,
            'review identity reused')
        need([r['id'] for r in ops if r['event'] == 'receipt'
              and r['facts'].get('session_sha256') == sha(reviewer)] == [group[5]['id'], group[8]['id']],
             'ambiguous review session')
        stages = {}
        for offset, phase in enumerate(('work', 'check', 'review')):
            triple = group[3*offset:3*offset+3]
            start, _, end = triple
            run = start['run']
            need(positive(run) and run > last and [r['event'] for r in triple] == ['reserved', 'launched', 'receipt']
                 and all((r['group'], r['phase'], r['run'], r['attempt'], r['permit']) ==
                         (job['group'], phase, run, i, start['permit']) for r in triple)
                 and sum(r['run'] == run for r in ops) == 3 + int(done and run == job['run']),
                 'repeated or misbound dispatch')
            stages[phase] = authorize(center, start, end['facts'])
            last = run
        if i < n:
            prior_return(job, group, original)
        result['history'].append(dict(attempt=i, verdict='PASS' if i == n else 'RETURN', stages=stages))
    need(job['selection'] == group[6]['facts']['selection'], 'review selection mismatch')
    result.update(source_sha256=proof['approval']['sha256'], candidate_sha256=proof['candidate_sha256'],
                  review_id=group[-1]['id'], review_s=group[-1]['time'])
    if done:
        a = rows[-1]
        need(a['event'] == 'accepted' and all(a[k] == group[-1][k] for k in
             ('phase', 'run', 'attempt', 'group', 'permit'))
             and re.fullmatch('[a-fA-F0-9-]{36}', a['facts']['request']),
             'wrong acceptance operation')
        result['accepted'] = dict(id=a['id'], run=a['run'], time=a['time'])
    else:
        result['pending'] = 'original acceptance'
    return result


def verify(state, first, following=None, preflight_97=False):
    center = state['team']['command_center']
    audit = center['audit']
    ops = audit['operations']
    need(audit['ok'] is True and positive(state['revision']) and re.fullmatch('[a-f0-9]{64}', audit['head'])
         and all(r['id'] == i and positive(r['time']) for i, r in enumerate(ops, 1)), 'invalid audit')
    jobs = {}
    for scope, keys in [(first, c.KEYS)] + ([(following, ('window',))] if following is not None else []):
        need(set(scope['jobs']) == set(keys) and re.fullmatch('[a-f0-9]{40}', scope['commit'])
             and scope['epoch'] == state['team']['gateway']['epoch']
             and all(state[k] == scope[k] for k in ('build', 'baseline', 'pid', 'runtime') if k in scope)
             and scope['build'] and scope['baseline'], 'scope or host mismatch')
        for key in keys:
            jobs[key] = verify_job(state, scope['jobs'][key], scope['commit'])
    need(len({v['ticket'] for v in jobs.values()}) == len(jobs), 'duplicate rolling tickets')
    if preflight_97:
        old = one(center['permits'], 97)
        need([jobs[k]['ticket'] for k in c.KEYS] == [122, 123] and old['op'] == 'activate'
             and old['groups'] == [122] and old['used'] == 329 and old['version'] == 797
             and not any(r['permit'] == 97 for r in ops), 'preflight history conflict')
        fresh = next((r for r in ops if r['job'] == 122 and r['event'] == 'reserved'), None)
        if fresh:
            p = one(center['permits'], fresh['permit'])
            need(p['id'] > 97 and p['used'] == old['used'] and p['epoch'] != old['epoch'],
                 'replacement grant mismatch')
    order = None
    if 'window' in jobs:
        start = next((r for r in ops if r['job'] == jobs['window']['ticket'] and r['event'] == 'reserved'), None)
        if start:
            for key in c.KEYS:
                prev = jobs[key]
                need(prev.get('review_id', start['id']) < start['id'] and prev['review_s'] <= start['time'],
                     'first reviews did not precede next batch')
            last = max(jobs[k]['review_id'] for k in c.KEYS)
            others = [r for r in ops if last < r['id'] < start['id'] and r['event'] == 'reserved']
            need(all(positive(r['job']) and positive(r['run']) for r in others), 'invalid intervening operation')
            order = dict(first_batch_last_review_id=last, next_reserved_id=start['id'],
                         intervening_reservations=[dict(id=r['id'], ticket=r['job'], run=r['run']) for r in others])
            order['accepted_before_next'] = all(jobs[k]['accepted'] and jobs[k]['accepted']['id'] < start['id']
                                                and jobs[k]['accepted']['time'] <= start['time'] for k in c.KEYS)
    return dict(format=1, revision=state['revision'], audit_head=audit['head'], jobs=jobs, order=order,
                snapshot_epoch_sha256=sha(first['epoch']),
                acceptance_scope='supplied tickets only at this snapshot epoch, independent of handoff timing',
                accepted_all=all(v['accepted'] for v in jobs.values()), unused_permit=97 if preflight_97 else None,
                unverified=['preflight cause', 'complete target coverage', 'uninterrupted handoff',
                            'tests', 'integration', 'release', 'billing'])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ('home', 'project', 'first', 'next', 'out'):
        parser.add_argument('--' + key, type=Path, required=key != 'next')
    parser.add_argument('--preflight-97', action='store_true')
    a = parser.parse_args()
    home, project = a.home.resolve(strict=True), a.project.resolve(strict=True)
    paths = [p.resolve() for p in (a.first, a.next, a.out) if p]
    need(len(set(paths)) == len(paths) and not a.out.exists() and not a.out.is_symlink()
         and all(not p.is_relative_to(home) and not p.is_relative_to(project)
                 and not any((d / '.git').exists() for d in p.parents) for p in paths),
         'use distinct private paths and a new receipt')
    first, following = c.load(a.first), c.load(a.next) if a.next else None
    report = verify(c.snapshot(home, project), first, following, a.preflight_97)
    with paths[-1].open('xb') as f:
        f.write(json.dumps(report, sort_keys=True, indent=2).encode())
        f.flush()
        os.fsync(f.fileno())
    return 0 if report['accepted_all'] else 3


if __name__ == '__main__':
    try:
        sys.exit(main())
    except c.Blocked as e:
        print('blocked:', e, file=sys.stderr)
        sys.exit(2)
    except (OSError, HTTPException, ValueError, TypeError, KeyError, IndexError, AttributeError):
        print('blocked: invalid input or snapshot', file=sys.stderr)
        sys.exit(2)
