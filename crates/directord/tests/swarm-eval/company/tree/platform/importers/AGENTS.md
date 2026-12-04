# platform/importers

Reads what customers and banks send us (CSV files) and turns it into requests for the billing
api: a bank file into `payment.record` requests, an invoice file into `invoice.create` requests.

- Run the tests from this folder: `python3 -m unittest discover -s tests -t .`
- Try it: `python3 -m importers bank nordbank samples/nordbank.csv`
- Standard library only; keep it working on Python 3.9.
- It builds on `ledgerlite` (`../../ledgerlite`) and writes requests for the api (`../api`);
  `importers/_deps.py` puts both on the import path. `tests/test_into_api.py` feeds a file's
  requests to the real api.
- A row that can't be used is never dropped silently: it goes in the result's rejects.
