"""S7.14b cold API handoff on one disposable pilot ledger.

python -I -B -X utf8 checks/s714_handoff.py EXE [--previous OLD_EXE]
"""
import argparse
from hashlib import file_digest
from http.client import HTTPConnection
import json
from pathlib import Path
import sys
import time
from uuid import uuid4

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial


ACTOR = 2


class CheckFailure(RuntimeError):
    pass


def check(ok, label):
    if not ok:
        raise CheckFailure(label)


def take(item, expected, request=None):
    return dict(area='inbox', request=request or str(uuid4()), expected=expected,
                body=dict(op='inbox_take', id=item))


def receipt_request(request):
    return dict(area='receipt', request=request, expected=0, body=None)


def receipt(p, request):
    return p.call('team', receipt_request(request), actor=ACTOR)['result']


def control_lookup(p, original, *, actor=1, want=200):
    return p.call('team', dict(area='receipt_query', body=original),
                  actor=actor, want=want).get('result')


def verify_control_lookup(p, sent, rejected):
    before = inbox_state(p)
    accepted = dict(request=sent['request'], found=True, accepted=True)
    check(control_lookup(p, sent) == accepted, '主控原发送回执不符')
    check(control_lookup(p, rejected) ==
          dict(request=rejected['request'], found=True, accepted=False), '主控拒绝回执不符')
    unknown = dict(sent, request=str(uuid4()))
    check(control_lookup(p, unknown) ==
          dict(request=unknown['request'], found=False, accepted=None), '主控未知号返回了回执')
    control_lookup(p, sent, actor=ACTOR, want=409)
    conflict = dict(sent, body=dict(sent['body'], summary='同号异文'))
    response = p.call('team', dict(area='receipt_query', body=conflict), want=409)
    check('请求号冲突' in response.get('error', ''), '主控异文未被拒绝')
    p.call('team', receipt_request(sent['request']), want=409)
    check(inbox_state(p) == before, '主控核对推进了业务')
    return accepted


def keys_without_effect(p, state):
    gate = state['team']['gateway']['codex']
    audit = state['team']['command_center']['audit']
    check(state['mode'] == 'pilot' and not state['issue'] and not state['busy'],
          'pilot 模式或宿主状态异常')
    check(not state['items'] and not any((p.path / 'runs').iterdir()), '出现额外任务或调用')
    check(state['executor_seat']['state'] == 'free', '执行席被占用')
    check(gate['pending'] is None and not gate['enabled'] and not gate['remaining']
          and gate['used'] == gate['codex_used'] == gate['deepseek_used'] == 0,
          '出现派发许可、预扣或调用')
    check(audit['ok'] and not audit['operations'], '存在派发审计事件')


def inbox_state(p):
    state = p.status()
    keys_without_effect(p, state)
    rows = state['team']['inbox']['messages']
    taken = []
    for row in rows:
        recipients = row['recipients']
        check(len(recipients) == 1 and recipients[0]['role'] == ACTOR,
              '消息收件范围变化')
        check(row['held'] == 0 and not row['reservations'], '出现额外资源领取')
        person = recipients[0]
        check(person['taken'] == (person['taken_at'] is not None), '收件时间与状态不符')
        taken.append((row['id'], person['taken_at']))
    return state['team']['version'], dict(taken)


def raw_team(p, payload, *, actor=1, disconnect=False, want=200):
    connection = HTTPConnection('127.0.0.1', p.port, timeout=5)
    headers = {'Origin': f'http://127.0.0.1:{p.port}', 'Content-Type': 'application/json'}
    if actor == 1:
        headers.update({'X-Workflow-Access': p.access, 'X-Workflow-Token': p.token})
    else:
        headers['X-Workflow-Seat'] = p.seats[actor]
    body = payload if isinstance(payload, bytes) else packed(payload)
    try:
        connection.request('POST', '/api/team', body=body, headers=headers)
        # Send a complete request once and deliberately leave its response unread.
        if not disconnect:
            response = connection.getresponse()
            check(response.status == want, 'HTTP 包裹大小或身份边界不符')
            return json.load(response)
    finally:
        connection.close()


def packed(payload):
    return json.dumps(payload, ensure_ascii=False, separators=(',', ':')).encode('utf8')


def wait_for_control_send(p, original):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        result = control_lookup(p, original)
        if result['found']:
            check(result == dict(request=original['request'], found=True, accepted=True),
                  '脱线主控发送未获成功回执')
            rows = p.status()['team']['inbox']['messages']
            matches = [row for row in rows if row['summary'] == original['body']['summary']]
            check(len(matches) == 1 and matches[0]['required'] == 1, '脱线发送未保留唯一原件')
            return matches[0]['id']
        time.sleep(.1)
    raise CheckFailure('主控发送未确认持久化')


def verify_body_boundary(p):
    limit = 64 * 1024
    before = inbox_state(p)
    original = dict(area='inbox', request=str(uuid4()), expected=before[0],
                    body=dict(op='inbox_role', role=ACTOR, active=True, groups=['']))
    original['body']['groups'][0] = 'x' * (limit - len(packed(original)))
    check(len(packed(original)) == limit, '原信封未达到大小边界')
    wrapper = packed(dict(area='receipt_query', body=original))
    check(limit < len(wrapper) <= limit + 64, '测试查询超出包裹范围')
    result = raw_team(p, wrapper)['result']
    check(result == dict(request=original['request'], found=False, accepted=None),
          '接近 64KiB 的未命中查询回执不符')
    raw_team(p, wrapper, actor=ACTOR, want=413)
    raw_team(p, b'{"area":"inbox",' + wrapper[1:], want=413)
    original['body']['groups'][0] += 'x'
    raw_team(p, original, want=413)
    raw_team(p, wrapper + b' ' * 65, want=413)
    literal_array = [original[key] for key in ('area', 'request', 'expected', 'body')]
    array_wrapper = packed(dict(area='receipt_query', body=literal_array))
    raw_team(p, array_wrapper.ljust(limit + 1), want=413)
    literal_array[-1] = dict(op='inbox_take', id=1)
    raw_team(p, dict(area='receipt_query', body=literal_array), want=409)
    check(inbox_state(p) == before, '大小边界检查改变了业务')


def handoff(p):
    home = p.path.resolve(strict=True)
    check(home.parent == p.work.resolve() and home.name == 'pilot', '非专用临时 pilot')
    process_a, token_a = p.p, p.token
    p.issue(ACTOR)
    seat_a = p.seats[ACTOR]
    p.team(1, 'inbox_role', role=ACTOR, active=True, groups=['handoff'])
    ids = []
    sends = []
    for name in ('原件一', '原件二'):
        original_send = dict(area='inbox', request=str(uuid4()),
                             expected=p.status()['team']['version'],
                             body=dict(op='inbox_send', mode='each', roles=[ACTOR],
                                       groups=['handoff'], summary=name, material='隔离接续样例',
                                       until=int(time.time()) + 300))
        if not ids:
            raw_team(p, original_send, disconnect=True)
            ids.append(wait_for_control_send(p, original_send))
        else:
            sent = p.call('team', original_send)['result']
            check(sent['required'] == 1, '发送未绑定唯一收件岗')
            ids.append(sent['id'])
        sends.append(original_send)
    first, second = ids
    rejected = dict(sends[0], request=str(uuid4()))
    failure = p.call('team', rejected, want=409)
    check('版本冲突' in failure.get('error', ''), '主控旧版发送未被拒绝')
    original_disposition = verify_control_lookup(p, sends[0], rejected)
    old_version, baseline = inbox_state(p)
    check(first != second and baseline == {first: None, second: None}, '原件初始状态不符')
    original = take(first, old_version)
    raw_team(p, original, actor=ACTOR, disconnect=True)
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        a_version, committed = inbox_state(p)
        if committed.get(first) is not None:
            break
        time.sleep(.1)
    else:
        raise CheckFailure('首次请求未确认持久化')
    check(a_version == old_version + 1 and committed.get(second) is None
          and set(committed) == {first, second}, '首次请求的持久效果不符')
    p.action('stop')
    check(process_a.wait(15) == 0, 'A 未正常停止')
    p.start()
    b = p.status()
    check(p.path.resolve(strict=True) == home and p.p.pid != process_a.pid and b['pid'] == p.p.pid
          and p.token != token_a, 'B 未用同一账本建立新进程')
    b_version, b_taken = inbox_state(p)
    check(b_version >= a_version and b_taken == committed, 'B 未保留 A 的原收件状态')

    # Both a stale process token and an obsolete role seat are rejected at ingress.
    p.token, token_b = token_a, p.token
    try:
        p.call('command', dict(op='pause', request=str(uuid4())), want=403)
    finally:
        p.token = token_b
    p.call('team', receipt_request(original['request']), actor=ACTOR, want=403)
    p.issue(ACTOR)
    check(p.seats[ACTOR] != seat_a, 'B 未签发新席位')
    check(verify_control_lookup(p, sends[0], rejected) == original_disposition,
          '冷重开改变主控原发送回执')
    before = inbox_state(p)
    stale = p.call('team', take(second, old_version), actor=ACTOR, want=409)
    check('版本冲突' in stale.get('error', ''), '新席位的旧业务版本未被拒绝')

    expected = dict(actor=ACTOR, request=original['request'], found=True, accepted=True)
    check(receipt(p, original['request']) == expected, 'B 查不到原号成功回执')
    check(control_lookup(p, original) ==
          dict(request=original['request'], found=False, accepted=None), '主控看到席位私有回执')
    verify_body_boundary(p)
    unknown = str(uuid4())
    check(receipt(p, unknown) == dict(actor=ACTOR, request=unknown, found=False, accepted=None),
          '未知号返回了回执')
    p.call('team', receipt_request(original['request']), want=409)
    replayed = p.call('team', original, actor=ACTOR)['result']
    check(replayed == {'replay': True}, '原信封没有去重')
    conflict = p.call('team', take(second, old_version, original['request']), actor=ACTOR, want=409)
    check('请求号冲突' in conflict.get('error', ''), '同号异文未被拒绝')
    check(inbox_state(p) == before and receipt(p, original['request']) == expected,
          '拒绝或重放改变了业务或原回执')

    fresh = take(second, before[0])
    result = p.call('team', fresh, actor=ACTOR)['result']
    final_version, final_taken = inbox_state(p)
    check(final_version == before[0] + 1 and set(final_taken) == {first, second}
          and final_taken[first] == committed[first] and final_taken[second] is not None
          and result == dict(id=second, taken=final_taken[second]), 'B 的新号未准确领取第二条')
    check(receipt(p, fresh['request']) ==
          dict(actor=ACTOR, request=fresh['request'], found=True, accepted=True),
          'B 查不到新号回执')
    p.action('stop')
    check(p.p.wait(15) == 0, 'B 未正常停止')


def executable_digest(exe):
    with exe.open('rb') as binary:
        return file_digest(binary, 'sha256').hexdigest()


def host_identity(state):
    return state['project'], state['version'], state['build']


def previous_handoff(p, current_exe, previous_digest, current_digest, current_identity):
    home = p.path.resolve(strict=True)
    ledger = (home / 'ledger').resolve(strict=True)
    root = (p.work / 'source').resolve(strict=True)
    check(home.parent == p.work.resolve() and home.name == 'pilot' and ledger.parent == home,
          '跨版本试验账本越出临时 pilot')
    previous_process = p.p
    old = p.status()
    old_identity = host_identity(old)
    check(old['mode'] == 'pilot' and old['pid'] == previous_process.pid
          and Path(old['root']).resolve(strict=True) == root
          and old_identity[0] == current_identity[0]
          and old_identity[1] != current_identity[1]
          and old_identity[2] != current_identity[2]
          and old_identity[2] == previous_digest[:12],
          '旧程序项目、版本或受测摘要不符')
    p.team(1, 'inbox_role', role=ACTOR, active=True, groups=['handoff'])
    version, empty = inbox_state(p)
    check(not empty, '跨版本试验账本已有消息')
    original = dict(area='inbox', request=str(uuid4()), expected=version,
                    body=dict(op='inbox_send', mode='each', roles=[ACTOR], groups=['handoff'],
                              summary='上一版本原始收件', material='跨版本回执样例',
                              until=int(time.time()) + 300))
    sent = p.call('team', original)['result']
    check(sent['required'] == 1, '旧程序成功命令收件岗不符')
    rejected = dict(original, request=str(uuid4()))
    denied = p.call('team', rejected, want=409)
    check('版本冲突' in denied.get('error', ''), '旧程序未拒绝过时版本')
    old_version, old_messages = inbox_state(p)
    check(old_version == version + 1 and old_messages == {sent['id']: None},
          '旧程序的成功与拒绝效果不符')
    ledger_stat = ledger.stat()
    p.action('stop')
    check(previous_process.wait(15) == 0, '旧程序未正常停止')

    # Reuse the same Pilot configuration, without running init or copying the ledger.
    p.exe = current_exe
    p.start()
    fresh = p.status()
    check(p.p.pid != previous_process.pid and fresh['pid'] == p.p.pid
          and fresh['mode'] == 'pilot' and fresh['token'] != old['token']
          and Path(fresh['root']).resolve(strict=True) == root
          and p.path.resolve(strict=True) == home
          and (home / 'ledger').resolve(strict=True) == ledger
          and ledger.stat().st_ino == ledger_stat.st_ino
          and ledger.stat().st_dev == ledger_stat.st_dev
          and host_identity(fresh) == current_identity and fresh['build'] == current_digest[:12],
          '新程序未正常接续同一临时账本')
    p.issue(ACTOR)
    before = inbox_state(p)
    audit = p.status()['team']['command_center']['audit']
    check(before[0] >= old_version and before[1] == old_messages,
          '换版未保留旧程序的原收件状态')
    verify_control_lookup(p, original, rejected)
    check(inbox_state(p) == before and p.status()['team']['command_center']['audit'] == audit,
          '跨版本回执查询写入了业务或派发审计')
    p.action('stop')
    check(p.p.wait(15) == 0, '新程序未正常停止')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('--previous', type=Path, help='同一项目的受信上一版本宿主')
    args = parser.parse_args()
    try:
        current = args.exe.resolve(strict=True)
        previous = args.previous.resolve(strict=True) if args.previous is not None else None
        if previous is not None:
            check(previous != current, '上一版本与当前程序路径相同')
            previous_hash, current_hash = executable_digest(previous), executable_digest(current)
            check(previous_hash != current_hash, '两个程序摘要相同')
        with trial(current) as pilot:
            current_identity = host_identity(pilot.status()) if previous is not None else None
            handoff(pilot)
        if previous is not None:
            check(current_identity[2] == current_hash[:12], '当前程序摘要与状态不符')
            with trial(previous) as pilot:
                previous_handoff(pilot, current, previous_hash, current_hash, current_identity)
            print('S7.14b 跨版本通过 · 新程序只读查回旧程序的成功和拒绝回执')
    except CheckFailure as exc:
        print(f'S7.14b 失败 · {exc}', file=sys.stderr)
        return 1
    except Exception as exc:
        print(f'S7.14b 失败 · {type(exc).__name__}', file=sys.stderr)
        return 1
    print('S7.14b 通过 · 同一账本两进程接续，原号查回与去重，新号领取，无派发或计费')
    return 0


if __name__ == '__main__':
    sys.exit(main())
