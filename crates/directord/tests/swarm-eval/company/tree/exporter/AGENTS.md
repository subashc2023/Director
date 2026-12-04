#only exporter
# exporter

Writes CSV files for spreadsheets from the billing api's data (ledgerlite's spec, chapter 45).

- `python3 -m exporter invoices --data FILE --out FILE` and
  `python3 -m exporter reminders --data FILE --on DATE --out FILE`; `--out -` prints the file.
- Run the tests from this folder: `python3 -m unittest discover -s tests -t .`
- Standard library only; keep it working on Python 3.9.
- It builds on the client (`../client`), which `exporter/_deps.py` puts on the import path.
