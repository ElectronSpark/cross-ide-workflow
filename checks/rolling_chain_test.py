"""python -I -B checks/rolling_chain_test.py. Only in-memory snapshots."""
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rolling_chain as chain
from rolling_collect import Blocked, sha


class Chain(unittest.TestCase):
    def setUp(self):
        self.ops = []
        center = self.center = dict(audit=dict(ok=True, head='e'*64, operations=self.ops),
                                    requests=[], answers=[], permits=[dict(id=97, op='activate',
                                    groups=[122], version=797, used=329, epoch='old', answers=[97])])
        base = dict(baseline='a'*40, build='local')
        self.state = dict(base, revision=10, items=[],
                          team=dict(gateway=dict(epoch='live'), command_center=center))
        self.first, self.following = (dict(base, epoch='live', commit='d'*40, jobs={}) for _ in range(2))
        self.add(self.first, 'overlap', 122, 1, True)
        self.add(self.first, 'coverage', 123, 7)
        self.add(self.following, 'window', 125, 10)

    def add(self, manifest, key, job, run, revise=False):
        item = dict(id=job, group=job, title=key)
        manifest['jobs'][key] = dict(item, fingerprint=sha(key + '\nprivate'))
        item.update(detail='private', prior=[], task=job, checks=int(revise), state='done', phase='review')
        self.state['items'].append(item)
        grant = dict(job=job, paid_calls=1, complexity='simple', allow_revision=revise,
                     runtime_sha256='f'*64, version=5)
        common = dict(actor=1, time=1, models=grant, route=None, limit=6 if revise else 3,
                      epoch='prior' if revise else 'live', until=100)
        self.center['requests'].append(dict(id=job, key=key, kind='dispatch', job=job, group=job,
                                            attempt=0, phase='work', version=6, run=0, affected=[job]))
        picks = {}
        for role, model in [('make','deepseek-v4-pro'), ('revise','gpt-6.2-sol'),
                            ('check','gpt-6.3-astra'), ('review','gpt-6.3-astra')]:
            picks[role] = dict(model=model, tier='standard', fallback=False,
                               executor='deepseek-harness' if role == 'make' else 'codex')
        self.center['answers'].append(dict(common, id=job, group=job, request=job, key=key,
                                           role_policy=2, choice='approve', version=6,
                                           model_binding=dict(grant=grant, role_bindings=picks)))
        self.center['permits'].append(dict(common, op='activate', id=job, answers=[job], groups=[job],
                                           retry=0, used=328+run, pending=None, overlap=False, version=7))
        for n in range(1, 2+int(revise)):
            fail = n == 1 and revise
            author = f'00000000-0000-0000-0000-{run:012d}'
            reviewer = f'00000000-0000-0000-0000-{run+1:012d}'
            candidate = '\x60\x60\x60rust\n// private\n\x60\x60\x60'
            review = 'RETURN\nfix' if fail else 'PASS\nok'
            record = dict(author=author, reviewer=reviewer, attempt=n, candidate=candidate, review=review)
            seal = sha(f'office/{job}/{run}/candidate\n{candidate}')
            binding = dict(revision=n, reviewer=run+1001, context=run+1001, seat='Blind', branch=3,
                           task=job, digest=list(bytes.fromhex(seal)))
            if fail:
                item['prior'].append(dict(record, reason='fix'))
            else:
                item.update(record, selection=picks['review'], run=run+2, binding=binding)
            for offset, phase in enumerate(('work','check','review')):
                pick = picks[('make' if n == 1 else 'revise') if not offset else phase]
                common_facts = dict(epoch=common['epoch'], fence=run, input_sha256=sha(str(run)))
                identity = sha(reviewer if offset else author)
                origin = dict(common_facts, policy_version=5, role_policy=2, executor=pick['executor'],
                              selection=pick, used=329+run, remaining=common['limit'] - 3*(n-1) - offset - 1,
                              binding=binding if offset == 2 else None,
                              session_sha256=identity if offset == 2 else None)
                launch = dict(started_sha256=sha(str(run)), wrapper=True)
                result = dict(common_facts, valid=True, transport_ok=True, started_sha256=sha(str(run)),
                              result_sha256=sha(str(run)), session_sha256=identity,
                              digest=sha([candidate,'CLEAN',review][offset]),
                              binding=None if offset == 0 or fail and offset == 2 else binding,
                              next_state='acceptance' if offset == 2 and not fail else 'queued')
                if offset == 0 and n == 1:
                    result['provider'] = dict(model=pick['model'], provider='deepseek-account', disconnected=False)
                for event, facts in [('reserved',origin), ('launched',launch), ('receipt',result)]:
                    self.ops.append(dict(id=len(self.ops)+1, run=run, time=1, job=job, group=job,
                                         phase=phase, event=event, facts=facts, permit=job, attempt=n))
                run += 1
        self.ops.append(dict(self.ops[-1], event='accepted', id=len(self.ops)+1,
                             facts=dict(request='00000000-0000-0000-0000-000000000001')))

    def verify(self):
        return chain.verify(self.state, self.first, self.following, True)

    def test_revised_and_accepted(self):
        result = self.verify()
        self.assertTrue(result['accepted_all'] and result['order']['accepted_before_next'])
        self.assertNotIn('private', json.dumps(result))
        self.assertEqual(result['jobs']['overlap']['history'][1]['stages']['work']['model'], 'gpt-6.2-sol')
        self.assertEqual(result['jobs']['window']['accepted']['run'], 12)
        self.center['permits'].pop(0)
        self.assertTrue(chain.verify(self.state, self.first)['accepted_all'])

    def test_tampering(self):
        rows = self.ops
        item = self.state['items'][0]
        for obj, key, bad in [
            (item['binding'], 'revision', 3), (item['prior'][0], 'review', 'RETURN\nother'),
            (rows[5]['facts']['binding'], 'revision', 2), (rows[8]['facts'], 'valid', False),
            (rows[2]['facts']['provider'], 'disconnected', True), (rows[3]['facts']['selection'], 'tier','fast'),
            (rows[11]['facts'], 'meter', dict(reported_model='other')), (rows[9]['facts'], 'remaining', 0),
            (rows[18], 'run', 1), (rows[18], 'event', 'receipt'), (rows[20], 'time', 9),
            (self.center['answers'][0], 'choice', 'defer'), (self.center['permits'][0], 'used', 330),
            (self.center['permits'][1], 'epoch', 'live'), (self.center['requests'][1], 'job', 122),
            (self.state['items'][1], 'author', item['reviewer'].upper())]:
            with self.subTest(key=key), patch.dict(obj, {key: bad}):
                self.assertRaises(Blocked, self.verify)
        rows.append(dict(rows[0], id=len(rows)+1))
        self.assertRaises(Blocked, self.verify)

    def test_wrong_batch_order(self):
        self.ops[:] = self.ops[-10:] + self.ops[:-10]
        for i, row in enumerate(self.ops, 1):
            row['id'] = i
        self.assertRaises(Blocked, self.verify)

    def test_separate_revision_permit(self):
        c = self.center
        p, a, req = c['permits'][1], c['answers'][0], c['requests'][0]
        p['limit'] = a['limit'] = 3
        p['models']['allow_revision'] = False
        self.ops[8]['facts']['next_state'] = 'returned'
        for row in self.ops[:9:3]:
            row['facts']['remaining'] -= 3
        c['permits'].append(dict(p, id=126, answers=[126], epoch='live', models=None, used=332))
        c['answers'].append(dict(a, id=126, request=126, key='corrected', epoch='live', models=None))
        c['requests'].append(dict(req, id=126, run=3, attempt=1, key='corrected'))
        for row in self.ops[9:19]:
            row['permit'] = 126
            if 'epoch' in row['facts']:
                row['facts'].update(epoch='live', policy_version=None)
        self.assertTrue(self.verify()['accepted_all'])
        c['requests'][-1]['run'] = 0
        self.assertRaises(Blocked, self.verify)

    def test_earlier_review_and_later_acceptance(self):
        self.ops.append(self.ops.pop(28))
        for i, row in enumerate(self.ops, 1):
            row['id'] = i
        report = self.verify()
        self.assertTrue(report['accepted_all'])
        self.assertFalse(report['order']['accepted_before_next'])
        self.assertEqual(report['order']['intervening_reservations'], [])
        self.assertIn('complete target coverage', report['unverified'])

    def test_intervening_reservation(self):
        self.ops.insert(29, dict(event='reserved', job=124, run=18, permit=124, time=1))
        for i, row in enumerate(self.ops, 1):
            row['id'] = i
        report = self.verify()
        self.assertTrue(report['accepted_all'] and report['order']['accepted_before_next'])
        self.assertEqual(report['order']['intervening_reservations'], [dict(id=30, ticket=124, run=18)])

    def test_before_first_reservation(self):
        item = self.state['items'][-1]
        item.update(state='queued', phase='work', task=0, run=0, attempt=0, author='', reviewer='',
                    candidate='', review='', binding=None)
        del item['selection']
        self.assertRaises(Blocked, self.verify)  # stale operations still exist
        del self.ops[-10:]
        report = self.verify()
        self.assertIsNone(report['order'])
        self.assertEqual(report['jobs']['window']['pending'], 'first reservation')
        for key, bad in [('phase', 'review'), ('state', 'running'), ('attempt', 1), ('run', 1),
                         ('author', 'unexpected'), ('binding', {}), ('prior', [{}]), ('checks', 1)]:
            with self.subTest(key=key), patch.dict(item, {key: bad}):
                self.assertRaises(Blocked, self.verify)
        self.check_pending_cli()

    def test_pending_and_no_overwrite(self):
        self.ops.pop()
        self.state['items'][-1]['state'] = 'acceptance'
        self.check_pending_cli()

    def check_pending_cli(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ('project', 'home'):
                (root/name).mkdir()
            for name, scope in [('first',self.first), ('next',self.following)]:
                (root/name).write_text(json.dumps(scope), encoding='utf-8')
            args = ['test']
            for name in ('home','project','first','next','out'):
                args.extend(['--'+name, str(root/name)])
            with patch.object(sys, 'argv', args), patch.object(chain.c, 'snapshot', return_value=self.state):
                self.assertEqual(chain.main(), 3)
                self.assertRaises(Blocked, chain.main)
                self.assertFalse(chain.c.load(root/'out')['accepted_all'])
                args[-1] = str(root/'project'/'out')
                self.assertRaises(Blocked, chain.main)


if __name__ == '__main__':
    unittest.main()
