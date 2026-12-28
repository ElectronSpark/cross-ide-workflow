"""S7.12 隔离 HTTP 验收。真实 pilot 宿主与临时目录内的合成执行器。

python -I -B -X utf8 checks/s712_escalation.py EXE FIXTURE_EXE
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import sys
import time
from uuid import uuid4

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, approval, calls, native, quiet, trial
from s76 import post


REPORT = dict(kind='design', severity=2, complexity='complex',
              modules=['producer', 'reader'], evidence='空批次在模块交界处有歧义',
              proposal='先核定原目标内的空值协议')
DESIGN = dict(
    design='生产端输出空列表，读取端接受空列表',
    alternative='省略字段', reason='显式空列表使命令输入保持单一约定',
    parts=[dict(module='producer', clause='C1', task='S712-PRODUCER 输出空列表', depends=[]),
           dict(module='reader', clause='C2', task='S712-READER 接受空列表', depends=['producer'])],
    integration='合成生产端的空列表交给读取端后保持空列表',
)
ASTRA = 'gpt-6.3-astra'
SOL = 'gpt-6.2-sol'


def setup(p, *, design=DESIGN):
    (p.work / 's712-enabled').touch()
    samples = {'s712-report': 'ESCALATE\n' + json.dumps(REPORT, ensure_ascii=False),
               's712-design': json.dumps(design, ensure_ascii=False)}
    for name, sample in samples.items():
        (p.work / name).write_text(json.dumps(sample), encoding='ascii')
    p.action('new', title='隔离升级原单', detail='S712-PARENT 核对空批次输入和原约束')


def job(state, item):
    return next(row for row in state['items'] if row['id'] == item)


def wait_job(p, item, expected):
    until = time.monotonic() + 25
    while time.monotonic() < until:
        state = p.status()
        current = job(state, item)
        assert not state['issue'] and current['state'] != 'uncertain'
        if current['state'] == expected:
            return current
        assert current['state'] not in ('blocked', 'returned'), (item, current['state'])
        time.sleep(.08)
    raise TimeoutError(f'工单 {item} 预期 {expected}，仍为 {current["state"]}')


def basis(p):
    book = p.status()['team']['escalations']
    case, = book['cases']
    return dict(id=case['id'], version=book['version']), case


def escalation(p, op, want=200, actor=1, **fields):
    key, _ = basis(p)
    key.update(fields)
    command = request(p, 'escalations', op, **key)
    return p.call('team', command, actor=actor, want=want).get('result')


def decide(p, action, reason, **fields):
    _, case = basis(p)
    return escalation(p, 'decide', decision=action, level=case['level'], reason=reason, **fields)


def approve(p, item, *, complexity=None):
    before = p.status()
    center = before['team']['command_center']
    gate = native(before)
    assert gate['pending'] is None and not gate['remaining']
    row, = [row for row in center['requests'] if row['active'] and row['kind'] == 'dispatch'
            and row['job'] == item]
    assert row['group'] == item and row['affected'] == [item]
    fields = dict(limit=3, until=int(time.time()) + 300)
    if complexity:
        models = before['team']['resource_center']['models']
        fields['models'] = dict(job=item, version=models['version'], complexity=complexity,
                                paid_calls=0, allow_failover=False, allow_revision=False,
                                runtime_sha256='')
    answer = dict(key=row['key'], choice='approve', reason='仅本机隔离验收', **fields)
    result = post(p, 'ballot', answers=[answer])
    answer_id, = result['answers']
    assert result['activated'] is False
    approved = p.status()
    assert native(approved) == gate
    saved = approved['team']['command_center']['answers'][-1]
    assert saved['id'] == answer_id and saved['key'] == row['key']
    post(p, 'activate', keys=[row['key']], evidence='隔离参数已核对', **fields)
    permit = p.status()['team']['command_center']['permits'][-1]
    assert permit['groups'] == [item] and permit['answers'] == [answer_id]
    return permit['id']


def accept(p, card):
    assert card['state'] == 'acceptance' and card['review'].startswith('PASS\n')
    assert card['author'] and card['reviewer'] and card['author'] != card['reviewer']
    p.action('accept', id=card['id'], attempt=card['attempt'], run=card['run'])
    return wait_job(p, card['id'], 'done')


def digest(text):
    return sha256(text.encode('utf8')).hexdigest()


def check_child(card):
    assert card['state'] == 'done' and card['candidate'].startswith('candidate-S712-')
    return dict(job=card['id'], sha256=digest(card['candidate']),
                evidence='合成候选回读并核对签收后的模块产物')


def set_parent_candidate(p, integration):
    candidate = json.dumps(dict(producer=[], reader=[], integration=integration),
                           separators=(',', ':'))
    (p.work / 's712-report').write_text(json.dumps(candidate), encoding='ascii')
    return candidate


def check_parent_payload(p, card):
    key, case = basis(p)
    verification = case['parent_verification']
    children = verification['children']
    assert {child['module'] for child in children} == {'producer', 'reader'}
    assert len(children) == 2
    candidate = json.loads(card['candidate'])
    assert set(candidate) == {'producer', 'reader', 'integration'}

    def record(test, observed):
        try:
            test()
        except AssertionError:
            return dict(passed=False, evidence=f'Python 断言失败，读取值 {observed!r}')
        return dict(passed=True, evidence=f'Python 断言通过，读取值 {observed!r}')

    def producer():
        assert candidate['producer'] == []

    def reader():
        assert candidate['reader'] == candidate['producer'] == []

    def integration():
        assert candidate['integration'] == candidate['reader'] == candidate['producer'] == []

    tests = dict(producer=producer, reader=reader)
    checks = [dict(job=child['job'],
                   **record(tests[child['module']], candidate[child['module']]))
              for child in children]
    return dict(**key, verify_sha256=verification['verify_sha256'],
                job=card['id'], run=card['run'], attempt=card['attempt'],
                candidate_sha256=digest(card['candidate']),
                suite_sha256=sha256(Path(__file__).read_bytes()).hexdigest(),
                checks=checks, integration=record(integration, candidate['integration']))


def acceptance_advice(p, card, *, guard=None, denied=None, detail=None):
    state = p.status()
    if tuple(map(int, state['version'].split('.'))) < (5, 51, 2):
        return
    item = card['id']
    assert job(state, item) == card and card['state'] == 'acceptance'
    center = state['team']['command_center']
    hint = center['next'][str(item)]
    scheduler = state['scheduler']
    assert scheduler['item'] == item and scheduler['state'] == 'acceptance'
    if guard is None:
        assert hint['kind'] == 'acceptance' and 'escalation_guard' not in hint
        return

    assert hint['kind'] == 'blocked' and hint['escalation_guard'] == guard
    assert hint['reason'] == denied and hint['action']
    action = hint['action']
    if guard == 'design':
        assert all(step in action for step in ('退回修订', '独验'))
    elif detail == '外部实测失败':
        assert all(step in action for step in ('退回', '修订', '独验', '复验')) and '补证' not in action
    else:
        assert detail == '缺当前父单候选' and '复验' in action and '签收' not in action
    assert scheduler['label'] == hint['reason'] and scheduler['action'] == hint['action']
    assert scheduler['delay_ms'] is None

    def business(current):
        team = current['team']
        approval = team['command_center']
        gate = native(current)
        assert approval['audit']['ok'] and not current['busy'] and gate['pending'] is None
        return (current['items'], gate, current['executor_seat'], current['scheduler'],
                team['escalations'], team['integration'], approval['audit']['operations'],
                approval['requests'], approval['answers'], approval['permits'], calls(p))

    before = business(state)
    reply = p.call('team', request(p, 'command_center', 'ask', job=item,
                                   text='这个工单为什么还不能签收？'))['result']
    assert reply['linked'] is None
    after = p.status()
    updated = after['team']['command_center']
    assert len(updated['turns']) == len(center['turns']) + 1
    detail_text = card['error'] or card['reason']
    expected = (f"本工程 · 目标 {card['group']} / #{item} {card['title']}\n"
                f"{hint['text']}\n{detail_text[:1600]}").rstrip()
    assert updated['turns'][-1]['job'] == item and updated['turns'][-1]['answer'] == expected
    assert updated['next'] == center['next']
    assert business(after) == before


def deny_parent_accept(p, card, detail):
    denied = p.call('command', dict(op='accept', request=str(uuid4()), id=card['id'],
                                   attempt=card['attempt'], run=card['run']), want=409)
    assert detail in denied['error'], denied
    acceptance_advice(p, card, guard='parent', denied=denied['error'], detail=detail)


def record_parent_check(p, payload, passed):
    command = request(p, 'escalations', 'check_parent', **payload)
    result = p.call('team', command)['result']
    expected = {k: payload[k] for k in ('id', 'job', 'run', 'attempt')}
    expected.update(version=payload['version'] + 1, passed=passed,
                    source='controller_external')
    assert result == expected
    key, case = basis(p)
    assert key == dict(id=payload['id'], version=expected['version'])
    event = case['history'][-1]
    assert event['event'] == 'check_parent' and event['source'] == expected['source']
    assert event['passed'] is passed
    for field in ('job', 'run', 'attempt', 'integration'):
        assert event[field] == payload[field], field
    for field in ('verify_sha256', 'candidate_sha256', 'suite_sha256'):
        assert event[field] is None
    binding = [payload[k] for k in ('verify_sha256', 'job', 'run', 'attempt',
                                     'candidate_sha256', 'suite_sha256')]
    assert event['binding_sha256'] == digest(json.dumps(binding, separators=(',', ':')))
    assert event['checks'] == sorted(payload['checks'], key=lambda row: row['job'])
    assert p.call('team', command)['result'] == {'replay': True}
    unchanged = dict(payload, version=key['version'], checks=list(reversed(payload['checks'])))
    assert escalation(p, 'check_parent', **unchanged) == dict(expected, unchanged=True)
    assert basis(p) == (key, case)
    return event


def revise_failed_parent(p, card, payload, failed_event):
    key, case = basis(p)
    # Intentionally submit a contradictory pass to test the permanent failure fence.
    overwrite = dict(payload, version=key['version'],
                     integration=dict(passed=True, evidence='反例输入：尝试覆盖同候选失败'))
    denied = p.call('team', request(p, 'escalations', 'check_parent', **overwrite), want=409)
    assert '曾复验失败' in denied['error'], denied
    deny_parent_accept(p, card, '外部实测失败')
    stable = quiet(p, 13)
    original_calls = calls(p)
    assert job(stable, card['id']) == card and basis(p) == (key, case)

    p.action('stop')
    assert p.p.wait(15) == 0
    p.start()
    restarted = quiet(p, 13)
    assert calls(p) == original_calls and restarted['items'] == stable['items']
    # The new epoch can supersede outstanding approval requests, appending to the audit chain.
    old_center = stable['team']['command_center']
    new_center = restarted['team']['command_center']
    before, after = old_center['audit'], new_center['audit']
    assert after['ok'] and before['ok']
    assert after['operations'] == before['operations'] and after['legacy'] == before['legacy']
    assert after['imported'] == before['imported']
    assert old_center['answers'] == new_center['answers'] and old_center['permits'] == new_center['permits']
    delta = len(new_center['requests']) - len(old_center['requests'])
    assert delta >= 0 and after['count'] == before['count'] + delta, (before['count'], after['count'], delta)
    assert (after['head'] == before['head']) == (delta == 0)
    assert basis(p) == (key, case)
    deny_parent_accept(p, card, '外部实测失败')

    identity = dict(id=card['id'], run=card['run'], attempt=card['attempt'])
    p.action('return', reason='组合空批次输出 null，修订为显式空列表', **identity)
    # A first return can already be queued. Never retry a queued request.
    returned = job(p.status(), card['id'])
    assert returned['state'] in ('queued', 'returned')
    assert returned['prior'][-1]['candidate'] == card['candidate']
    assert returned['prior'][-1]['review'] == card['review']
    assert returned['run'] == card['run'] and returned['attempt'] == card['attempt']
    if returned['state'] == 'returned':
        p.action('retry', reason='沿原父单重新制作并独验', **identity)
    queued = quiet(p, 13)
    assert job(queued, card['id'])['state'] == 'queued' and calls(p) == original_calls
    revised_text = set_parent_candidate(p, [])
    permit = approve(p, card['id'])
    revised = wait_job(p, card['id'], 'acceptance')
    assert revised['candidate'] == revised_text and revised['task'] == card['task']
    assert revised['run'] != card['run'] and revised['attempt'] == card['attempt'] + 1
    assert revised['author'] != card['author'] and revised['reviewer'] != card['reviewer']
    deny_parent_accept(p, revised, '缺当前父单候选')
    new_payload = check_parent_payload(p, revised)
    assert new_payload['verify_sha256'] == payload['verify_sha256']
    assert new_payload['candidate_sha256'] != payload['candidate_sha256']
    assert all(row['passed'] for row in new_payload['checks']) and new_payload['integration']['passed']
    escalation(p, 'check_parent', want=409,
               **dict(new_payload, candidate_sha256=payload['candidate_sha256']))
    record_parent_check(p, new_payload, True)
    assert failed_event in basis(p)[1]['history']
    return revised, permit


def complete(p, *, repair=False):
    setup(p)
    for tail in (2, 3):
        p.action('new', title=f'隔离后继 {tail}', detail=f'仅登记后继 {tail}')
    first = approve(p, 1)
    original = wait_job(p, 1, 'blocked')
    state = quiet(p, 1)
    case = basis(p)[1]
    assert case['state'] == 'open' and case['level'] == 1 and case['job'] == original['id']
    assert case['run'] == original['run'] and case['attempt'] == 1 and case['report'] == REPORT
    assert original['candidate'] == '' and native(state)['remaining'] == 0

    created = escalation(p, 'plan', reason='核定原范围内双模块设计')
    designer = created['designer']
    assert created['state'] == 'planning'
    assert quiet(p, 1)['team']['planning']['groups'] == [designer, 1, 2, 3]
    p.call('command', dict(op='retry', request=str(uuid4()), id=1, attempt=1,
                           run=original['run'], reason='旧重试不可绕过升级案'), want=409)
    escalation(p, 'plan', reason='重复设计必须拒绝', want=409)
    escalation(p, 'decompose', digest='a' * 64, reason='未签收设计不可拆分', want=409)
    plan_permit = approve(p, designer, complexity='complex')
    candidate = wait_job(p, designer, 'acceptance')
    assert json.loads(candidate['candidate']) == DESIGN
    design_digest = digest(candidate['candidate'])
    escalation(p, 'decompose', digest=design_digest, reason='独验通过仍需正式签收', want=409)
    acceptance_advice(p, candidate)
    accept(p, candidate)
    escalation(p, 'decompose', digest='b' * 64, reason='错版设计不可拆分', want=409)
    split = escalation(p, 'decompose', digest=design_digest, reason='只拆原设计列明的两项')
    producer, reader = split['children']
    assert split['state'] == 'planned' and split['designer'] == designer
    assert quiet(p, 4)['team']['planning']['groups'] == [producer, reader, 1, 2, 3]
    impact = escalation(p, 'impact', changed=['producer'], reason='生产端改动传播到读取端')
    assert impact['affected'] == [producer, reader] and impact['retained'] == []
    evidence = dict(digest=design_digest, integration='合成组合核对')
    escalation(p, 'verify', checks=[], want=409, **evidence)

    producer_permit = approve(p, producer, complexity='simple')
    producer_job = accept(p, wait_job(p, producer, 'acceptance'))
    checked = escalation(p, 'check_parts', digest=design_digest, checks=[check_child(producer_job)])
    assert checked['checked'] == [producer] and checked['pending'] == [reader]
    escalation(p, 'verify', checks=[], want=409, **evidence)
    keep = escalation(p, 'impact', changed=['reader'], reason='仅读取端变化不影响生产端已有证据')
    assert keep['affected'] == [reader] and keep['retained'] == keep['reusable'] == [producer]
    reader_permit = approve(p, reader, complexity='simple')
    reader_job = accept(p, wait_job(p, reader, 'acceptance'))
    assert [producer_job['candidate'], reader_job['candidate']] == [
        'candidate-S712-PRODUCER', 'candidate-S712-READER']
    reader_check = check_child(reader_job)
    escalation(p, 'verify', checks=[dict(reader_check, sha256='c' * 64)], want=409, **evidence)
    verified = escalation(p, 'verify', checks=[reader_check], **evidence)
    assert verified['state'] == 'closed' and verified['reused'] == [producer]
    state = quiet(p, 10)
    parent = job(state, 1)
    assert parent['state'] == 'queued' and parent['task'] == original['task']
    assert parent['run'] == original['run'] and parent['attempt'] == 1
    assert evidence['integration'] in parent['reason'] and native(state)['remaining'] == 0

    key, case = basis(p)
    verification = case['parent_verification']
    assert verification['design_sha256'] == design_digest and verification['designer'] == designer
    assert verification['parent_run'] == original['run'] and verification['parent_attempt'] == 1
    assert verification['children'] == [
        dict(job=child['id'], module=module, run=child['run'], attempt=child['attempt'],
             sha256=digest(child['candidate']))
        for module, child in [('producer', producer_job), ('reader', reader_job)]
    ]
    candidate_text = set_parent_candidate(p, None if repair else [])
    last = approve(p, 1)
    card = wait_job(p, 1, 'acceptance')
    assert card['task'] == original['task'] and card['attempt'] == 2
    assert card['candidate'] == candidate_text and card['review'].startswith('PASS\n')
    payload = check_parent_payload(p, card)
    assert all(row['passed'] for row in payload['checks'])
    assert payload['integration']['passed'] is not repair

    deny_parent_accept(p, card, '缺当前父单候选')
    p.issue(4)
    assert 'escalations' not in p.view(4)
    escalation(p, 'check_parent', actor=4, want=409, **payload)
    escalation(p, 'check_parent', want=409, **dict(payload, checks=payload['checks'][:-1]))
    escalation(p, 'check_parent', want=409, **dict(payload, version=key['version'] - 1))
    escalation(p, 'check_parent', want=409, **dict(payload, verify_sha256='0' * 64))
    escalation(p, 'check_parent', want=409, **dict(payload, attempt=card['attempt'] - 1))
    escalation(p, 'check_parent', want=409, **dict(payload, suite_sha256='0' * 64))
    if not repair:
        p.action('pause')
        escalation(p, 'check_parent', want=409, **payload)
        p.action('resume')
    assert basis(p) == (key, case) and job(quiet(p, 13), 1) == card
    event = record_parent_check(p, payload, not repair)

    rounds = [(designer, plan_permit), (producer, producer_permit), (reader, reader_permit), (1, last)]
    if repair:
        card, revised_permit = revise_failed_parent(p, card, payload, event)
        rounds.append((1, revised_permit))
    acceptance_advice(p, card)
    accepted = accept(p, card)
    assert accepted['task'] == original['task'] and accepted['attempt'] == (3 if repair else 2)
    final = quiet(p, 16 if repair else 13)
    assert final['team']['planning']['groups'] == [2, 3]
    assert all(job(final, tail)['attempt'] == 0 for tail in (2, 3))
    assert native(final)['codex_used'] == (16 if repair else 13)
    assert native(final)['deepseek_used'] == 0
    audit = final['team']['command_center']['audit']
    assert audit['ok'] and not audit['legacy']
    reserves = [row for row in audit['operations'] if row['event'] == 'reserved']
    expected = [(1, 'work', first)] + [(item, phase, permit) for item, permit in rounds
                                      for phase in ('work', 'check', 'review')]
    assert [(row['job'], row['phase'], row['permit']) for row in reserves] == expected
    assert [(run, phase) for run, phase, _ in calls(p)] == [(r['run'], r['phase']) for r in reserves]
    for row in reserves[1:]:
        model = SOL if row['job'] in (producer, reader) and row['phase'] == 'work' else ASTRA
        pick = row['facts']['selection']
        assert pick['executor'] == 'codex' and pick['model'] == model, (row['job'], row['phase'], pick)
        receipt, = [op for op in audit['operations'] if op['event'] == 'receipt' and op['run'] == row['run']]
        assert receipt['facts']['meter']['reported_model'] == model
    print(f'S7.13a parent pilot: {len(reserves)} calls, parent signed, repair={repair}')


def parent_failure_and_retry(p):
    complete(p, repair=True)


def decisions(p):
    setup(p)
    approve(p, 1)
    original = wait_job(p, 1, 'blocked')
    key, case = basis(p)
    p.issue(4)
    assert 'escalations' not in p.view(4)
    decide(p, 'raise', '非主控拒绝', actor=4, want=409)
    decide(p, 'raise', '旧版拒绝', version=key['version'] - 1, want=409)
    decide(p, 'raise', '附带越权优先级拒绝', priority=0, want=409)
    p.action('pause')
    decide(p, 'raise', '停令拒绝', want=409)
    p.action('resume')
    raise_command = request(p, 'escalations', 'decide', **key, level=case['level'],
                            decision='raise', reason='目标约束交 L0 核对')
    assert p.call('team', raise_command)['result']['level'] == 0
    assert p.call('team', raise_command)['result'] == {'replay': True}
    decide(p, 'raise', 'L0 不再上报', want=409)
    assert decide(p, 'reject', '保留目标与约束，沿原接口核对')['job_state'] == 'queued'
    quiet(p, 1)
    approve(p, 1)
    repeated = wait_job(p, 1, 'blocked')
    _, same = basis(p)
    assert repeated['run'] != original['run'] and repeated['task'] == original['task']
    assert same['id'] == case['id'] and same['run'] == repeated['run'] and same['attempt'] == 2
    decide(p, 'resume', '没有新证据不得重试', want=409)
    added = decide(p, 'supplement', '新增 样例核对原格式')
    unchanged = decide(p, 'supplement', '新增　 样例核对原格式')
    assert unchanged['unchanged'] and unchanged['version'] == added['version']
    assert decide(p, 'resume', '有新样例后沿原范围续办')['state'] == 'closed'
    state = quiet(p, 2)
    assert job(state, 1)['state'] == 'queued' and native(state)['remaining'] == 0
    history = basis(p)[1]['history']
    assert [e['event'] for e in history] == ['report', 'decision', 'decision', 'report', 'decision', 'decision']
    assert [e['decision'] for e in history if e['event'] == 'decision'] == [
        'raise', 'reject', 'supplement', 'resume']
    print('S7.12 decisions pilot: L0, stale and non-controller rejection, replay, one same-cause case')


def design_candidate(p):
    approve(p, 1)
    wait_job(p, 1, 'blocked')
    designer = escalation(p, 'plan', reason='核定原范围内双模块设计')['designer']
    approve(p, designer, complexity='complex')
    candidate = wait_job(p, designer, 'acceptance')
    assert candidate['review'].startswith('PASS\n')
    return candidate


def invalid_design_return(p):
    incomplete = dict(DESIGN, parts=DESIGN['parts'][:1])
    setup(p, design=incomplete)
    candidate = design_candidate(p)
    assert json.loads(candidate['candidate']) == incomplete
    item = candidate['id']
    card = dict(id=item, attempt=candidate['attempt'], run=candidate['run'])
    key, case = basis(p)
    denied = p.call('command', dict(op='accept', request=str(uuid4()), **card), want=409)
    assert '退回修订' in denied['error']
    acceptance_advice(p, candidate, guard='design', denied=denied['error'])
    stable = quiet(p, 4)
    assert job(stable, item) == candidate and basis(p) == (key, case)
    audit = stable['team']['command_center']['audit']
    assert not any(row['event'] == 'accepted' and row['job'] == item for row in audit['operations'])

    reason = '设计缺少读取模块，按原范围修订后重新独验'
    p.action('return', reason=reason, **card)
    returned = wait_job(p, item, 'returned')
    prior, = returned['prior']
    assert returned['reason'] == reason and returned['phase'] == 'work'
    assert returned['run'] == card['run'] and returned['attempt'] == card['attempt']
    assert prior['candidate'] == candidate['candidate'] and prior['review'] == candidate['review']
    assert basis(p) == (key, case)
    quiet(p, 4)
    print('S7.12 invalid design pilot: PASS kept at acceptance after 409, explicit return recorded')


def replace_conflicted_design(p):
    setup(p)
    signed = accept(p, design_candidate(p))
    signed_digest = digest(signed['candidate'])
    escalation(p, 'plan', replace_digest=signed_digest, reason='仍可拆分时禁止重拟', want=409)
    identical = json.loads(signed['candidate'])['parts'][0]['task']
    p.action('new', title='签收后另行登记的相同工作', detail=identical)
    before = p.status()
    conflicting = before['items'][-1]
    assert conflicting['detail'] == identical and conflicting['state'] == 'queued'
    key, case = basis(p)
    escalation(p, 'decompose', digest=signed_digest, reason='现有重复工单阻止拆分', want=409)
    assert basis(p) == (key, case) and p.status()['items'] == before['items']
    escalation(p, 'plan', replace_digest='a' * 64, reason='旧摘要不能重拟当前设计', want=409)
    replacement = escalation(p, 'plan', replace_digest=signed_digest, reason='核准重拟重复部分')
    revised = replacement['designer']
    assert revised > conflicting['id'] and replacement['id'] == case['id']
    assert replacement['state'] == 'planning' and replacement['children'] == []

    after = approval(p, 4, revised)
    assert after['team']['planning']['groups'] == [revised, 1, conflicting['id']]
    assert job(after, signed['id']) == signed and job(after, conflicting['id']) == conflicting
    new_card = job(after, revised)
    assert new_card['state'] == 'queued' and new_card['attempt'] == new_card['run'] == 0
    assert f'重拟原设计 #{signed["id"]}' in new_card['title']
    refreshed_key, refreshed = basis(p)
    assert refreshed_key['version'] == key['version'] + 1 and refreshed['plan']['designer'] == revised
    replan = refreshed['history'][-1]
    assert replan['kind'] == 'replan' and replan['replaced_designer'] == signed['id']
    center = after['team']['command_center']
    assert center['answers'] == before['team']['command_center']['answers']
    assert center['permits'] == before['team']['command_center']['permits']
    print('S7.12 design replacement pilot: duplicate blocked split, old signature retained, new design awaits approval')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    args = parser.parse_args()
    exe, fixture = args.exe.resolve(strict=True), args.fixture.resolve(strict=True)
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('请启用断言，使用独立编译的 checks/s7_fixture.rs 假执行器')
    host_digest = sha256(exe.read_bytes()).hexdigest()
    print('host', host_digest, 'fixture', sha256(fixture.read_bytes()).hexdigest(), flush=True)
    for scenario in (decisions, complete, parent_failure_and_retry,
                     invalid_design_return, replace_conflicted_design):
        trial(exe, fixture, host_digest, scenario)
