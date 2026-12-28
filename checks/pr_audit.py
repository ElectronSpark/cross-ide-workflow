"""Read-only audit of caller-supplied originals against existing PR checkpoints."""
import json
from hashlib import sha256

from pr_receipt import ReceiptConflict, envelope, existing_checkpoint, invoke, queried, require


def audit(directory, instance, originals, *, query):
    """Return one bounded, redacted audit result per original, in input order."""
    require(type(originals) in (list, tuple) and 1 <= len(originals) <= 32 and callable(query),
            'audit requires 1 to 32 original envelopes and one query callback')
    with existing_checkpoint(directory, instance) as (_, data):
        rows = data['receipts']
        verified = {}
        for original in originals:
            encoded = envelope(original)
            frozen = json.loads(encoded)
            event = frozen['body']['event']
            repo_id, delivery = event['repo_id'], event['delivery']
            key = f'{repo_id}/{delivery}'
            row = rows.get(key)
            if (key in verified or row is None or row['request'] != frozen['request']
                    or row['envelope_sha256'] != sha256(encoded).hexdigest()):
                raise ReceiptConflict('audit originals do not match the checkpoint')
            verified[key] = repo_id, delivery, row['request'], row['state'], encoded

        results = []
        for repo_id, delivery, request, saved, encoded in verified.values():
            status, response = invoke(query, dict(area='receipt_query', body=json.loads(encoded)))
            observed = queried(status, response, request)
            if observed == 'pending':
                conclusion = 'unverified'
            elif saved == 'pending':
                conclusion = 'reconcile'
            else:
                conclusion = 'matched' if observed == saved else 'conflict'
            results.append(dict(repo_id=repo_id, delivery=delivery, state=saved, conclusion=conclusion))
        return results
