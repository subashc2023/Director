# client

The billing client: what other programs and people use to talk to the billing api.

- `billing_client.requests` builds the api's requests, `billing_client.replies` reads its
  replies into named tuples with ledgerlite's `Money`, and `billing_client.transport` sends
  them. There is no network here: `transport.Local` calls the api in this process.
- The command line: `python3 -m billing_client --data samples/demo.json balance INV-2026-0002 --on 2026-03-20`.
  `--data` names a JSON file of requests that are sent first, in order, to a fresh api.
- Run the tests from this folder: `python3 -m unittest discover -s tests -t .`
- Standard library only; keep it working on Python 3.9.
- It builds on the api (`../platform/api`), and through it on `ledgerlite`;
  `billing_client/_deps.py` puts the api on the import path. The handbook's examples
  (`../handbook`) run this command line, so its output is part of what users are told.
